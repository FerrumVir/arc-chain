#!/usr/bin/env python3

from __future__ import annotations

import argparse
from dataclasses import dataclass
import errno
import http.client
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from typing import Any, Sequence


MAX_HEALTH_BODY_BYTES = 65_536
MAX_LOG_EXCERPT_BYTES = 32_768
ALLOWED_HEALTH_STATUSES = frozenset(("ok", "degraded"))
ALLOWED_RPC_HOSTS = frozenset(("127.0.0.1",))
SECTION_HEADER_RE = re.compile(r"^\s*\[([^\]]+)\]\s*$")
VERSION_ASSIGNMENT_RE = re.compile(
    r'^\s*version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"\s*$'
)
TEMP_PREFIX_RE = re.compile(r"^[A-Za-z0-9._-]+$")
WINDOWS_RETRYABLE_WINERRORS = frozenset((5, 32, 145))
WINDOWS_RETRYABLE_ERRNOS = frozenset((errno.EACCES, errno.EBUSY, errno.ENOTEMPTY))
PROBE_SLEEPER_CODE = (
    "from pathlib import Path\n"
    "import sys, time\n"
    "Path(sys.argv[1]).write_text('ready', encoding='utf-8')\n"
    "time.sleep(300)\n"
)


class HeadlessSmokeError(RuntimeError):
    pass


class ProcessOwnershipError(RuntimeError):
    pass


class SmokeInterrupted(RuntimeError):
    pass


@dataclass(frozen=True)
class ProcessStopResult:
    pid: int
    platform: str
    already_exited: bool
    terminated: bool
    killed: bool
    returncode: int


@dataclass(frozen=True)
class HealthProbeResult:
    ready: bool
    http_status: int | None
    status_value: str | None
    detail: str


@dataclass(frozen=True)
class HeadlessSmokeResult:
    expected_version: str
    node_version_output: str
    cli_version_output: str
    health_status: str
    smoke_dir: Path
    stop_result: ProcessStopResult


@dataclass(frozen=True)
class ProcessProbeResult:
    target_stop: ProcessStopResult
    sentinel_survived_target_stop: bool
    sentinel_stop: ProcessStopResult


def ensure_native_process_ownership_runtime() -> None:
    if sys.platform in ("cygwin", "msys") or (
        os.environ.get("RUNNER_OS") == "Windows" and os.name != "nt"
    ):
        raise ProcessOwnershipError(
            "Windows process ownership requires native Win32 Python (os.name='nt'), "
            f"got os.name={os.name!r}, sys.platform={sys.platform!r}"
        )


def validate_positive_finite(name: str, value: float) -> float:
    if not math.isfinite(value) or value <= 0.0:
        raise ValueError(f"{name} must be finite and positive, got {value!r}")
    return value


def validate_regular_file(label: str, path: Path) -> Path:
    if not path.is_file() or path.is_symlink():
        raise HeadlessSmokeError(f"{label} must be an existing regular file: {path}")
    return path


def read_workspace_version(cargo_toml: Path) -> str:
    validate_regular_file("Cargo.toml", cargo_toml)
    in_workspace_package = False
    for line in cargo_toml.read_text(encoding="utf-8").splitlines():
        section_match = SECTION_HEADER_RE.match(line)
        if section_match is not None:
            in_workspace_package = (
                section_match.group(1).strip() == "workspace.package"
            )
            continue
        if in_workspace_package:
            version_match = VERSION_ASSIGNMENT_RE.match(line)
            if version_match is not None:
                return version_match.group(1)
    raise HeadlessSmokeError(
        f"could not find [workspace.package] version in {cargo_toml}"
    )


def version_output_matches(output: str, expected_version: str) -> bool:
    pattern = re.compile(rf" {re.escape(expected_version)}(?:\s|$)")
    return pattern.search(output) is not None


def verify_binary_versions(
    node_command: Sequence[str],
    cli_command: Sequence[str],
    expected_version: str,
    timeout_seconds: float = 15.0,
) -> tuple[str, str]:
    validate_positive_finite("timeout_seconds", timeout_seconds)
    if not node_command:
        raise HeadlessSmokeError("node command must not be empty")
    if not cli_command:
        raise HeadlessSmokeError("cli command must not be empty")

    try:
        node_result = subprocess.run(
            [*node_command, "--version"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout_seconds,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise HeadlessSmokeError(f"node --version execution failed: {exc}") from exc

    if node_result.returncode != 0:
        raise HeadlessSmokeError(
            f"node --version failed with exit code {node_result.returncode}: "
            f"{node_result.stderr.strip()}"
        )
    if not version_output_matches(node_result.stdout, expected_version):
        raise HeadlessSmokeError(
            f"node --version output {node_result.stdout.strip()!r} "
            f"does not match workspace version {expected_version!r}"
        )

    try:
        cli_result = subprocess.run(
            [*cli_command, "--version"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=timeout_seconds,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        raise HeadlessSmokeError(f"cli --version execution failed: {exc}") from exc

    if cli_result.returncode != 0:
        raise HeadlessSmokeError(
            f"cli --version failed with exit code {cli_result.returncode}: "
            f"{cli_result.stderr.strip()}"
        )
    if not version_output_matches(cli_result.stdout, expected_version):
        raise HeadlessSmokeError(
            f"cli --version output {cli_result.stdout.strip()!r} "
            f"does not match workspace version {expected_version!r}"
        )

    return node_result.stdout.strip(), cli_result.stdout.strip()


def probe_localhost_health(
    host: str,
    port: int,
    timeout_seconds: float = 2.0,
) -> HealthProbeResult:
    if host not in ALLOWED_RPC_HOSTS:
        raise HeadlessSmokeError(
            f"rpc host must be loopback 127.0.0.1, got {host!r}"
        )
    if not 1 <= port <= 65535:
        raise HeadlessSmokeError(f"rpc port out of range: {port}")
    validate_positive_finite("timeout_seconds", timeout_seconds)

    connection = http.client.HTTPConnection(host, port, timeout=timeout_seconds)
    try:
        connection.request("GET", "/health", headers={"Connection": "close"})
        response = connection.getresponse()
        http_status = response.status
        raw_body = response.read(MAX_HEALTH_BODY_BYTES + 1)
    except (OSError, http.client.HTTPException) as exc:
        return HealthProbeResult(
            ready=False,
            http_status=None,
            status_value=None,
            detail=f"{type(exc).__name__}: {exc}",
        )
    finally:
        connection.close()

    if len(raw_body) > MAX_HEALTH_BODY_BYTES:
        return HealthProbeResult(
            ready=False,
            http_status=http_status,
            status_value=None,
            detail="health response exceeded byte limit",
        )
    if http_status != 200:
        return HealthProbeResult(
            ready=False,
            http_status=http_status,
            status_value=None,
            detail=f"HTTP {http_status}",
        )
    try:
        decoded = raw_body.decode("utf-8")
        payload = json.loads(decoded)
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        return HealthProbeResult(
            ready=False,
            http_status=http_status,
            status_value=None,
            detail=f"invalid health JSON: {exc}",
        )
    if not isinstance(payload, dict):
        return HealthProbeResult(
            ready=False,
            http_status=http_status,
            status_value=None,
            detail="health JSON payload is not an object",
        )
    status_value = payload.get("status")
    if isinstance(status_value, str) and status_value in ALLOWED_HEALTH_STATUSES:
        return HealthProbeResult(
            ready=True,
            http_status=http_status,
            status_value=status_value,
            detail=f"HTTP 200 status={status_value}",
        )
    return HealthProbeResult(
        ready=False,
        http_status=http_status,
        status_value=status_value if isinstance(status_value, str) else None,
        detail=f"HTTP 200 non-ready status={status_value!r}",
    )


def stop_owned_process(
    proc: subprocess.Popen[Any],
    terminate_timeout_seconds: float = 10.0,
    kill_timeout_seconds: float = 5.0,
) -> ProcessStopResult:
    ensure_native_process_ownership_runtime()
    validate_positive_finite("terminate_timeout_seconds", terminate_timeout_seconds)
    validate_positive_finite("kill_timeout_seconds", kill_timeout_seconds)

    existing_returncode = proc.poll()
    if existing_returncode is not None:
        return ProcessStopResult(
            pid=proc.pid,
            platform=os.name,
            already_exited=True,
            terminated=False,
            killed=False,
            returncode=existing_returncode,
        )

    terminated = False
    killed = False
    try:
        proc.terminate()
        terminated = True
    except ProcessLookupError:
        terminated = False
    except PermissionError as exc:
        if os.name != "nt" or getattr(exc, "winerror", None) != 5:
            raise ProcessOwnershipError(
                f"permission denied terminating owned child pid {proc.pid}: {exc}"
            ) from exc
        terminated = False

    try:
        returncode = proc.wait(timeout=terminate_timeout_seconds)
        return ProcessStopResult(
            pid=proc.pid,
            platform=os.name,
            already_exited=not terminated,
            terminated=terminated,
            killed=False,
            returncode=returncode,
        )
    except subprocess.TimeoutExpired:
        pass

    try:
        proc.kill()
        killed = True
    except ProcessLookupError:
        killed = False
    except PermissionError as exc:
        if os.name != "nt" or getattr(exc, "winerror", None) != 5:
            raise ProcessOwnershipError(
                f"permission denied killing owned child pid {proc.pid}: {exc}"
            ) from exc
        killed = False

    try:
        returncode = proc.wait(timeout=kill_timeout_seconds)
    except subprocess.TimeoutExpired as exc:
        raise ProcessOwnershipError(
            f"owned child pid {proc.pid} did not exit after terminate "
            f"({terminate_timeout_seconds:.2f}s) and kill ({kill_timeout_seconds:.2f}s)"
        ) from exc

    return ProcessStopResult(
        pid=proc.pid,
        platform=os.name,
        already_exited=False,
        terminated=terminated,
        killed=killed,
        returncode=returncode,
    )


def read_bounded_log_tail(
    log_path: Path,
    max_bytes: int = MAX_LOG_EXCERPT_BYTES,
) -> str:
    if max_bytes <= 0:
        raise ValueError(f"max_bytes must be positive, got {max_bytes}")
    with log_path.open("rb") as handle:
        size = os.fstat(handle.fileno()).st_size
        if size > max_bytes:
            handle.seek(size - max_bytes)
        data = handle.read(max_bytes)
    return data.decode("utf-8", errors="replace")


def is_windows_retryable_remove_error(exc: OSError) -> bool:
    if os.name != "nt":
        return False
    winerror = getattr(exc, "winerror", None)
    if winerror in WINDOWS_RETRYABLE_WINERRORS:
        return True
    return exc.errno in WINDOWS_RETRYABLE_ERRNOS


def make_tree_writable_without_following_symlinks(root: Path) -> None:
    file_mode = (stat.S_IREAD | stat.S_IWRITE) if os.name == "nt" else 0o600
    dir_mode = (stat.S_IREAD | stat.S_IWRITE) if os.name == "nt" else 0o700
    for current_root, dir_names, file_names in os.walk(root, followlinks=False):
        current_path = Path(current_root)
        if not current_path.is_symlink():
            try:
                os.chmod(current_path, dir_mode)
            except OSError:
                pass
        for dir_name in dir_names:
            dir_path = current_path / dir_name
            if not dir_path.is_symlink():
                try:
                    os.chmod(dir_path, dir_mode)
                except OSError:
                    pass
        for file_name in file_names:
            file_path = current_path / file_name
            if not file_path.is_symlink():
                try:
                    os.chmod(file_path, file_mode)
                except OSError:
                    pass


def remove_isolated_directory(
    path: Path,
    windows_retry_attempts: int = 10,
    windows_retry_delay_seconds: float = 0.1,
) -> None:
    if path.is_symlink():
        raise OSError(f"refusing to remove symlinked directory path: {path}")
    if not path.exists():
        return
    attempts = windows_retry_attempts if os.name == "nt" else 1
    if attempts < 1:
        raise ValueError(f"windows_retry_attempts must be >= 1, got {attempts}")
    for attempt in range(1, attempts + 1):
        make_tree_writable_without_following_symlinks(path)
        try:
            shutil.rmtree(path)
            return
        except FileNotFoundError:
            return
        except OSError as exc:
            if attempt >= attempts or not is_windows_retryable_remove_error(exc):
                raise
            time.sleep(windows_retry_delay_seconds)


def run_headless_smoke(
    *,
    node_command: Sequence[str],
    cli_command: Sequence[str],
    cargo_toml: Path,
    genesis_path: Path,
    rpc_host: str = "127.0.0.1",
    rpc_port: int = 19944,
    p2p_port: int = 19945,
    health_timeout_seconds: float = 20.0,
    poll_interval_seconds: float = 0.25,
    request_timeout_seconds: float = 2.0,
    terminate_timeout_seconds: float = 10.0,
    kill_timeout_seconds: float = 5.0,
    temp_dir_prefix: str = "arc-pretag-headless.",
    temp_parent: Path | None = None,
) -> HeadlessSmokeResult:
    ensure_native_process_ownership_runtime()
    if rpc_host not in ALLOWED_RPC_HOSTS:
        raise HeadlessSmokeError(
            f"rpc host must be loopback 127.0.0.1, got {rpc_host!r}"
        )
    if not 1 <= rpc_port <= 65535:
        raise HeadlessSmokeError(f"rpc port out of range: {rpc_port}")
    if not 0 <= p2p_port <= 65535:
        raise HeadlessSmokeError(f"p2p port out of range: {p2p_port}")
    if not TEMP_PREFIX_RE.fullmatch(temp_dir_prefix):
        raise HeadlessSmokeError(f"unsafe temp dir prefix: {temp_dir_prefix!r}")
    validate_positive_finite("health_timeout_seconds", health_timeout_seconds)
    validate_positive_finite("poll_interval_seconds", poll_interval_seconds)
    validate_positive_finite("request_timeout_seconds", request_timeout_seconds)
    validate_positive_finite("terminate_timeout_seconds", terminate_timeout_seconds)
    validate_positive_finite("kill_timeout_seconds", kill_timeout_seconds)
    validate_regular_file("genesis.toml", genesis_path)

    expected_version = read_workspace_version(cargo_toml)
    node_version_output, cli_version_output = verify_binary_versions(
        node_command,
        cli_command,
        expected_version,
    )

    smoke_dir = Path(
        tempfile.mkdtemp(
            prefix=temp_dir_prefix,
            dir=str(temp_parent) if temp_parent is not None else None,
        )
    )
    log_path = smoke_dir / "node.log"
    data_dir = smoke_dir / "data"
    proc: subprocess.Popen[bytes] | None = None
    primary_error: BaseException | None = None
    cleanup_errors: list[str] = []
    stop_result: ProcessStopResult | None = None
    healthy_probe: HealthProbeResult | None = None
    last_probe: HealthProbeResult | None = None
    log_excerpt = ""

    try:
        node_args = [
            *node_command,
            "--rpc",
            f"{rpc_host}:{rpc_port}",
            "--p2p-port",
            str(p2p_port),
            "--eth-rpc-port",
            "0",
            "--data-dir",
            str(data_dir),
            "--genesis",
            str(genesis_path),
            "--no-community",
        ]
        with log_path.open("xb") as log_handle:
            proc = subprocess.Popen(
                node_args,
                stdin=subprocess.DEVNULL,
                stdout=log_handle,
                stderr=subprocess.STDOUT,
                close_fds=True,
            )

        deadline = time.monotonic() + health_timeout_seconds
        while True:
            exit_code = proc.poll()
            if exit_code is not None:
                raise HeadlessSmokeError(
                    f"headless node exited prematurely with code {exit_code}"
                )
            remaining_for_request = max(0.1, deadline - time.monotonic())
            probe = probe_localhost_health(
                rpc_host,
                rpc_port,
                timeout_seconds=min(request_timeout_seconds, remaining_for_request),
            )
            last_probe = probe
            if probe.ready:
                healthy_probe = probe
                break
            remaining = deadline - time.monotonic()
            if remaining <= 0.0:
                detail = last_probe.detail if last_probe is not None else "no probe"
                raise HeadlessSmokeError(
                    f"headless node did not report truthful health within "
                    f"{health_timeout_seconds:.2f}s (last probe: {detail})"
                )
            time.sleep(min(poll_interval_seconds, remaining))
    except (
        HeadlessSmokeError,
        ProcessOwnershipError,
        SmokeInterrupted,
        OSError,
        KeyboardInterrupt,
    ) as exc:
        primary_error = exc
    finally:
        if proc is not None:
            try:
                stop_result = stop_owned_process(
                    proc,
                    terminate_timeout_seconds=terminate_timeout_seconds,
                    kill_timeout_seconds=kill_timeout_seconds,
                )
            except ProcessOwnershipError as exc:
                cleanup_errors.append(str(exc))

        if primary_error is not None and log_path.is_file():
            try:
                log_excerpt = read_bounded_log_tail(log_path, MAX_LOG_EXCERPT_BYTES)
            except OSError as exc:
                cleanup_errors.append(f"failed reading node log {log_path}: {exc}")

        try:
            remove_isolated_directory(smoke_dir)
        except OSError as exc:
            cleanup_errors.append(f"failed removing smoke directory {smoke_dir}: {exc}")

    if primary_error is not None:
        if isinstance(primary_error, (SmokeInterrupted, KeyboardInterrupt)):
            if cleanup_errors:
                sys.stderr.write(
                    f"cleanup errors during interrupt: {'; '.join(cleanup_errors)}\n"
                )
            raise primary_error
        parts = [str(primary_error)]
        if cleanup_errors:
            parts.append(f"cleanup errors: {'; '.join(cleanup_errors)}")
        if log_excerpt:
            parts.append(f"node.log tail:\n{log_excerpt}")
        raise HeadlessSmokeError("\n".join(parts)) from primary_error

    if cleanup_errors:
        raise ProcessOwnershipError("; ".join(cleanup_errors))

    if healthy_probe is None or healthy_probe.status_value is None or stop_result is None:
        raise HeadlessSmokeError("headless smoke completed without verified state")

    return HeadlessSmokeResult(
        expected_version=expected_version,
        node_version_output=node_version_output,
        cli_version_output=cli_version_output,
        health_status=healthy_probe.status_value,
        smoke_dir=smoke_dir,
        stop_result=stop_result,
    )


def wait_for_ready_marker(
    proc: subprocess.Popen[Any],
    marker_path: Path,
    timeout_seconds: float,
    label: str,
) -> None:
    deadline = time.monotonic() + timeout_seconds
    while True:
        exit_code = proc.poll()
        if exit_code is not None:
            raise ProcessOwnershipError(
                f"{label} child exited before ready marker with code {exit_code}"
            )
        if marker_path.is_file():
            return
        remaining = deadline - time.monotonic()
        if remaining <= 0.0:
            raise ProcessOwnershipError(
                f"{label} child did not write ready marker within {timeout_seconds:.2f}s"
            )
        time.sleep(min(0.02, remaining))


def run_native_ownership_probe(
    *,
    python_executable: str | None = None,
    ready_timeout_seconds: float = 10.0,
    terminate_timeout_seconds: float = 10.0,
    kill_timeout_seconds: float = 5.0,
    sentinel_verify_seconds: float = 0.1,
) -> ProcessProbeResult:
    ensure_native_process_ownership_runtime()
    validate_positive_finite("ready_timeout_seconds", ready_timeout_seconds)
    validate_positive_finite("terminate_timeout_seconds", terminate_timeout_seconds)
    validate_positive_finite("kill_timeout_seconds", kill_timeout_seconds)
    validate_positive_finite("sentinel_verify_seconds", sentinel_verify_seconds)

    interpreter = python_executable or sys.executable
    probe_dir = Path(tempfile.mkdtemp(prefix="arc-native-ownership-probe."))
    target_marker = probe_dir / "target.ready"
    sentinel_marker = probe_dir / "sentinel.ready"
    target: subprocess.Popen[bytes] | None = None
    sentinel: subprocess.Popen[bytes] | None = None
    target_stop: ProcessStopResult | None = None
    sentinel_stop: ProcessStopResult | None = None
    sentinel_survived = False
    primary_error: BaseException | None = None
    cleanup_errors: list[str] = []

    try:
        target = subprocess.Popen(
            [interpreter, "-B", "-I", "-c", PROBE_SLEEPER_CODE, str(target_marker)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        sentinel = subprocess.Popen(
            [interpreter, "-B", "-I", "-c", PROBE_SLEEPER_CODE, str(sentinel_marker)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        wait_for_ready_marker(target, target_marker, ready_timeout_seconds, "target")
        wait_for_ready_marker(
            sentinel, sentinel_marker, ready_timeout_seconds, "sentinel"
        )
        if target.pid == sentinel.pid:
            raise ProcessOwnershipError("target and sentinel unexpectedly shared a pid")

        target_stop = stop_owned_process(
            target,
            terminate_timeout_seconds=terminate_timeout_seconds,
            kill_timeout_seconds=kill_timeout_seconds,
        )
        if target_stop.already_exited or target.poll() is None:
            raise ProcessOwnershipError(
                f"owned target child was not terminated cleanly: {target_stop}"
            )

        time.sleep(sentinel_verify_seconds)
        if sentinel.poll() is not None:
            raise ProcessOwnershipError(
                f"stopping owned target unexpectedly terminated sentinel child "
                f"(exit code {sentinel.returncode})"
            )
        sentinel_survived = True
    except (ProcessOwnershipError, SmokeInterrupted, OSError, KeyboardInterrupt) as exc:
        primary_error = exc
    finally:
        if target is not None and target.poll() is None:
            try:
                stop_owned_process(
                    target,
                    terminate_timeout_seconds=terminate_timeout_seconds,
                    kill_timeout_seconds=kill_timeout_seconds,
                )
            except ProcessOwnershipError as exc:
                cleanup_errors.append(f"target cleanup failed: {exc}")

        if sentinel is not None:
            try:
                sentinel_stop = stop_owned_process(
                    sentinel,
                    terminate_timeout_seconds=terminate_timeout_seconds,
                    kill_timeout_seconds=kill_timeout_seconds,
                )
            except ProcessOwnershipError as exc:
                cleanup_errors.append(f"sentinel cleanup failed: {exc}")

        try:
            remove_isolated_directory(probe_dir)
        except OSError as exc:
            cleanup_errors.append(f"probe temp dir cleanup failed: {exc}")

    if primary_error is not None:
        if isinstance(primary_error, (SmokeInterrupted, KeyboardInterrupt)):
            if cleanup_errors:
                sys.stderr.write(
                    f"cleanup errors during probe interrupt: {'; '.join(cleanup_errors)}\n"
                )
            raise primary_error
        if cleanup_errors:
            raise ProcessOwnershipError(
                f"{primary_error}; cleanup errors: {'; '.join(cleanup_errors)}"
            ) from primary_error
        raise primary_error

    if cleanup_errors:
        raise ProcessOwnershipError("; ".join(cleanup_errors))

    if target_stop is None or sentinel_stop is None:
        raise ProcessOwnershipError("ownership probe completed without stop results")

    return ProcessProbeResult(
        target_stop=target_stop,
        sentinel_survived_target_stop=sentinel_survived,
        sentinel_stop=sentinel_stop,
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="headless-node-smoke.py",
        description="Bounded native subprocess ownership for ARC headless smoke and CI probes.",
    )
    subparsers = parser.add_subparsers(dest="subcommand", required=True)

    smoke_parser = subparsers.add_parser("smoke")
    smoke_parser.add_argument("--node-binary", required=True, type=Path)
    smoke_parser.add_argument("--cli-binary", required=True, type=Path)
    smoke_parser.add_argument("--cargo-toml", default=Path("Cargo.toml"), type=Path)
    smoke_parser.add_argument("--genesis", default=Path("genesis.toml"), type=Path)
    smoke_parser.add_argument("--rpc-host", default="127.0.0.1")
    smoke_parser.add_argument("--rpc-port", default=19944, type=int)
    smoke_parser.add_argument("--p2p-port", default=19945, type=int)
    smoke_parser.add_argument("--health-timeout-seconds", default=20.0, type=float)
    smoke_parser.add_argument("--poll-interval-seconds", default=0.25, type=float)
    smoke_parser.add_argument("--request-timeout-seconds", default=2.0, type=float)
    smoke_parser.add_argument("--terminate-timeout-seconds", default=10.0, type=float)
    smoke_parser.add_argument("--kill-timeout-seconds", default=5.0, type=float)
    smoke_parser.add_argument("--temp-dir-prefix", default="arc-pretag-headless.")

    probe_parser = subparsers.add_parser("probe")
    probe_parser.add_argument("--ready-timeout-seconds", default=10.0, type=float)
    probe_parser.add_argument("--terminate-timeout-seconds", default=10.0, type=float)
    probe_parser.add_argument("--kill-timeout-seconds", default=5.0, type=float)

    return parser


def install_termination_handlers() -> dict[int, Any]:
    previous: dict[int, Any] = {}

    def raise_interrupted(signum: int, _frame: Any) -> None:
        raise SmokeInterrupted(f"received signal {signum}")

    handled_names = ("SIGTERM", "SIGHUP")
    for signal_name in handled_names:
        signum = getattr(signal, signal_name, None)
        if signum is None:
            continue
        previous[signum] = signal.getsignal(signum)
        signal.signal(signum, raise_interrupted)
    return previous


def restore_termination_handlers(previous: dict[int, Any]) -> None:
    for signum, handler in previous.items():
        signal.signal(signum, handler)


def main(argv: Sequence[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    previous_handlers = install_termination_handlers()
    try:
        if args.subcommand == "smoke":
            node_binary = validate_regular_file("node binary", args.node_binary)
            cli_binary = validate_regular_file("cli binary", args.cli_binary)
            result = run_headless_smoke(
                node_command=[str(node_binary)],
                cli_command=[str(cli_binary)],
                cargo_toml=args.cargo_toml,
                genesis_path=args.genesis,
                rpc_host=args.rpc_host,
                rpc_port=args.rpc_port,
                p2p_port=args.p2p_port,
                health_timeout_seconds=args.health_timeout_seconds,
                poll_interval_seconds=args.poll_interval_seconds,
                request_timeout_seconds=args.request_timeout_seconds,
                terminate_timeout_seconds=args.terminate_timeout_seconds,
                kill_timeout_seconds=args.kill_timeout_seconds,
                temp_dir_prefix=args.temp_dir_prefix,
            )
            print(result.node_version_output)
            print(
                f"headless smoke verified: version={result.expected_version} "
                f"health={result.health_status} platform={result.stop_result.platform} "
                f"stopped_pid={result.stop_result.pid} killed={result.stop_result.killed}"
            )
            return 0

        if args.subcommand == "probe":
            probe_result = run_native_ownership_probe(
                ready_timeout_seconds=args.ready_timeout_seconds,
                terminate_timeout_seconds=args.terminate_timeout_seconds,
                kill_timeout_seconds=args.kill_timeout_seconds,
            )
            print(
                f"native process ownership probe verified: "
                f"platform={probe_result.target_stop.platform} "
                f"target_pid={probe_result.target_stop.pid} "
                f"sentinel_survived={probe_result.sentinel_survived_target_stop} "
                f"sentinel_pid={probe_result.sentinel_stop.pid}"
            )
            return 0

        raise HeadlessSmokeError(f"unsupported subcommand: {args.subcommand!r}")
    except (HeadlessSmokeError, ProcessOwnershipError, ValueError) as exc:
        sys.stderr.write(f"::error::{exc}\n")
        return 1
    except SmokeInterrupted as exc:
        sys.stderr.write(f"::error::interrupted: {exc}\n")
        return 143
    except KeyboardInterrupt:
        sys.stderr.write("::error::interrupted by keyboard\n")
        return 130
    finally:
        restore_termination_handlers(previous_handlers)


if __name__ == "__main__":
    raise SystemExit(main())
