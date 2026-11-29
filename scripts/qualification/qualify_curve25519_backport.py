#!/usr/bin/env python3
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import select
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from typing import Any

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None


SCHEMA_VERSION = "arc.qualification.curve25519-backport.v1"
PINNED_TEST_NAME = (
    "dalek_regression_tests::rustsec_2026_0620_edwards_vartime_multiscalar_mul_negate_lazy_regression"
)
DEFAULT_TEST_NAME = PINNED_TEST_NAME
EXPECTED_PINNED_ANSWER_HEX = "3467c6aa0cee2f61068fdcbd788b52ca056af230f04c5c3ba057f2eaaeb96b97"
PINNED_TOOLCHAIN_CHANNEL = "nightly-2026-03-16"
DEFAULT_TOOLCHAIN_CHANNEL = PINNED_TOOLCHAIN_CHANNEL
VENDOR_DALEK_REL = "vendor/third_party/curve25519-dalek-4.1.3"
IFMA_FIELD_REL = f"{VENDOR_DALEK_REL}/src/backend/vector/ifma/field.rs"
IFMA_EDWARDS_REL = f"{VENDOR_DALEK_REL}/src/backend/vector/ifma/edwards.rs"
KAT_SOURCE_REL = "crates/arc-crypto/src/dalek_regression_tests.rs"
CANONICAL_4_1_3_FIELD_SHA256 = (
    "e78789524cad9bdb4be2da87970da0a7852eb823c18a08df54f68683e69e4c0f"
)
SERIAL_RUSTFLAGS = '--cfg curve25519_dalek_backend="serial"'

KAT_ARITHMETIC_ASSERTION_MARKERS = (
    "vartime_multiscalar_mul output must decompress to a valid Edwards point",
    "vartime_multiscalar_mul output must match its decompressed on-curve point",
    "decompressed vartime_multiscalar_mul output must recompress identically",
    "vartime_multiscalar_mul output must preserve extended coordinate consistency",
    "vartime_multiscalar_mul output must remain torsion-free",
    "vartime_multiscalar_mul produced ",
)
KAT_PRODUCED_MARKER = "vartime_multiscalar_mul produced "
KAT_FORBIDDEN_SETUP_PANIC_MARKERS = (
    "pinned Edwards vector must be valid hex",
    "pinned Edwards vector must be 32 bytes",
    "pinned Edwards input point must decompress",
    "pinned input point ",
    "direct Edwards point sum must match pinned expected compressed point",
)

SNAPSHOT_RELATIVE_PATHS = (
    IFMA_FIELD_REL,
    IFMA_EDWARDS_REL,
    KAT_SOURCE_REL,
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
)

PATCHED_NEGATE_LAZY_BLOCK = (
    "    #[inline]\n"
    "    pub fn negate_lazy(&self) -> F51x4Unreduced {\n"
    "        let lo = u64x4::splat(72057594037927328u64);\n"
    "        let hi = u64x4::splat(72057594037927904u64);\n"
    "        F51x4Unreduced([\n"
    "            lo - self.0[0],\n"
    "            hi - self.0[1],\n"
    "            hi - self.0[2],\n"
    "            hi - self.0[3],\n"
    "            hi - self.0[4],\n"
    "        ])\n"
    "    }\n"
)

VULNERABLE_NEGATE_LAZY_BLOCK = (
    "    #[inline]\n"
    "    pub fn negate_lazy(&self) -> F51x4Unreduced {\n"
    "        let lo = u64x4::splat(36028797018963664u64);\n"
    "        let hi = u64x4::splat(36028797018963952u64);\n"
    "        F51x4Unreduced([\n"
    "            lo - self.0[0],\n"
    "            hi - self.0[1],\n"
    "            hi - self.0[2],\n"
    "            hi - self.0[3],\n"
    "            hi - self.0[4],\n"
    "        ])\n"
    "    }\n"
)

CPU_PROBE_RUST_SOURCE = (
    "fn main() {\n"
    "    #[cfg(target_arch = \"x86_64\")]\n"
    "    {\n"
    "        let avx2 = std::is_x86_feature_detected!(\"avx2\");\n"
    "        let avx512f = std::is_x86_feature_detected!(\"avx512f\");\n"
    "        let avx512vl = std::is_x86_feature_detected!(\"avx512vl\");\n"
    "        let avx512ifma = std::is_x86_feature_detected!(\"avx512ifma\");\n"
    "        println!(\n"
    "            \"{{\\\"target_arch\\\":\\\"x86_64\\\",\\\"avx2\\\":{},\\\"avx512f\\\":{},\\\"avx512vl\\\":{},\\\"avx512ifma\\\":{}}}\",\n"
    "            avx2, avx512f, avx512vl, avx512ifma\n"
    "        );\n"
    "    }\n"
    "    #[cfg(not(target_arch = \"x86_64\"))]\n"
    "    {\n"
    "        println!(\n"
    "            \"{{\\\"target_arch\\\":\\\"{}\\\",\\\"avx2\\\":false,\\\"avx512f\\\":false,\\\"avx512vl\\\":false,\\\"avx512ifma\\\":false}}\",\n"
    "            std::env::consts::ARCH\n"
    "        );\n"
    "    }\n"
    "}\n"
)

HEX40_RE = re.compile(r"^[0-9a-f]{40}$")
ANSI_ESCAPE_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
RUNNING_TEST_RE = re.compile(r"(?m)^running (\d+) tests?$")
TEST_RESULT_RE = re.compile(
    r"(?m)^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out;"
)
COMPILING_DALEK_RE = re.compile(r"(?m)^\s*Compiling curve25519-dalek v")

MAX_KAT_STREAM_BYTES = 2 * 1024 * 1024
MAX_HELPER_STREAM_BYTES = 256 * 1024
MAX_GIT_LS_FILES_BYTES = 4 * 1024 * 1024
MAX_LOG_EXCERPT_CHARS = 16384
READ_CHUNK_BYTES = 65536
PROCESS_TERM_GRACE_SECS = 10.0
PROCESS_KILL_GRACE_SECS = 5.0
PROCESS_POLL_INTERVAL_SECS = 0.05


class QualificationError(RuntimeError):
    pass


class QualificationInterrupted(BaseException):
    def __init__(self, signum: int) -> None:
        self.signum = signum
        try:
            sig_name = signal.Signals(signum).name
        except ValueError:
            sig_name = f"SIG{signum}"
        self.signal_name = sig_name
        super().__init__(f"qualification interrupted by {sig_name} ({signum})")


EXPECTED_QUALIFICATION_ERRORS = (
    QualificationError,
    OSError,
    subprocess.SubprocessError,
    tarfile.TarError,
    UnicodeDecodeError,
    ValueError,
)
CLEANUP_ERRORS = (
    QualificationError,
    OSError,
    subprocess.SubprocessError,
    ValueError,
)


class TerminationSignalGuard:
    def __init__(
        self,
        signals: tuple[int, ...] = (signal.SIGTERM, signal.SIGINT),
    ) -> None:
        self._signals = signals
        self._previous: dict[int, Any] = {}
        self._in_cleanup = False
        self.received_signal: int | None = None
        self.received_signal_name: str | None = None
        self.additional_signals: list[int] = []

    def enter_cleanup(self) -> None:
        self._in_cleanup = True

    def _handle_signal(self, signum: int, _frame: Any) -> None:
        if self.received_signal is None:
            self.received_signal = signum
            try:
                self.received_signal_name = signal.Signals(signum).name
            except ValueError:
                self.received_signal_name = f"SIG{signum}"
            if not self._in_cleanup:
                raise QualificationInterrupted(signum)
            return
        self.additional_signals.append(signum)

    def __enter__(self) -> TerminationSignalGuard:
        if threading.current_thread() is not threading.main_thread():
            raise QualificationError(
                "TerminationSignalGuard must be installed on the main thread"
            )
        installed: list[int] = []
        try:
            for sig in self._signals:
                prev = signal.signal(sig, self._handle_signal)
                self._previous[sig] = prev
                installed.append(sig)
        except (OSError, RuntimeError, ValueError, TypeError):
            for sig in installed:
                signal.signal(sig, self._previous[sig])
            self._previous.clear()
            raise
        return self

    def __exit__(self, _exc_type: Any, _exc: Any, _tb: Any) -> bool:
        for sig, prev in list(self._previous.items()):
            signal.signal(sig, prev)
        self._previous.clear()
        return False


def utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def ensure_regular_non_symlink(path: Path, label: str) -> os.stat_result:
    try:
        info = os.lstat(path)
    except FileNotFoundError as error:
        raise QualificationError(f"{label} does not exist: {path}") from error
    if stat.S_ISLNK(info.st_mode):
        raise QualificationError(f"{label} must not be a symlink: {path}")
    if not stat.S_ISREG(info.st_mode):
        raise QualificationError(f"{label} must be a regular file: {path}")
    return info


def ensure_dir_non_symlink(path: Path, label: str) -> None:
    try:
        info = os.lstat(path)
    except FileNotFoundError as error:
        raise QualificationError(f"{label} does not exist: {path}") from error
    if stat.S_ISLNK(info.st_mode):
        raise QualificationError(f"{label} must not be a symlink: {path}")
    if not stat.S_ISDIR(info.st_mode):
        raise QualificationError(f"{label} must be a directory: {path}")


def paths_overlap(left: Path, right: Path) -> bool:
    left_resolved = left.resolve()
    right_resolved = right.resolve()
    return (
        left_resolved == right_resolved
        or left_resolved in right_resolved.parents
        or right_resolved in left_resolved.parents
    )


def create_exclusive_dir(path: Path, label: str, mode: int) -> Path:
    if path.exists() or path.is_symlink():
        raise QualificationError(f"{label} already exists; refusing to reuse path: {path}")
    parent = path.parent
    if not parent.exists():
        parent.mkdir(parents=True, exist_ok=True)
    ensure_dir_non_symlink(parent, f"{label} parent")
    resolved_parent = parent.resolve()
    target = resolved_parent / path.name
    if target.exists() or target.is_symlink():
        raise QualificationError(f"{label} already exists; refusing to reuse path: {target}")
    target.mkdir(mode=mode, parents=False, exist_ok=False)
    return target


def strip_ansi(text: str) -> str:
    return ANSI_ESCAPE_RE.sub("", text)


def bound_excerpt(text: str, max_chars: int = MAX_LOG_EXCERPT_CHARS) -> str:
    if len(text) <= max_chars:
        return text
    marker = "\n--- TRUNCATED MIDDLE IN SUMMARY EXCERPT ---\n"
    half = max((max_chars - len(marker)) // 2, 256)
    return text[:half] + marker + text[-half:]


def validate_owned_pgid(pgid: int) -> None:
    if pgid <= 1 or pgid == os.getpid() or pgid == os.getpgrp():
        raise QualificationError(f"refusing unsafe process group id: {pgid}")


def process_group_exists(pgid: int) -> bool:
    validate_owned_pgid(pgid)
    try:
        os.killpg(pgid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def drain_owned_process_group(
    pgid: int,
    proc: subprocess.Popen[Any],
    term_grace_secs: float = PROCESS_TERM_GRACE_SECS,
    kill_grace_secs: float = PROCESS_KILL_GRACE_SECS,
    force_terminate: bool = False,
) -> dict[str, Any]:
    validate_owned_pgid(pgid)
    pending_interrupt: QualificationInterrupted | None = None

    def is_drained() -> bool:
        leader_exited = proc.poll() is not None
        if not leader_exited:
            return False
        return not process_group_exists(pgid)

    def wait_until_drained(grace_secs: float) -> bool:
        nonlocal pending_interrupt
        deadline = time.monotonic() + max(grace_secs, 0.0)
        while True:
            if is_drained():
                return True
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return is_drained()
            try:
                time.sleep(min(PROCESS_POLL_INTERVAL_SECS, remaining))
            except QualificationInterrupted as exc:
                if pending_interrupt is None:
                    pending_interrupt = exc

    if not force_terminate and is_drained():
        return {
            "pgid": pgid,
            "drained": True,
            "signaled_term": False,
            "signaled_kill": False,
            "stray_descendants_found": False,
        }

    stray_descendants_found = (
        not force_terminate and proc.poll() is not None and process_group_exists(pgid)
    )
    signaled_term = False
    signaled_kill = False

    try:
        os.killpg(pgid, signal.SIGTERM)
        signaled_term = True
    except ProcessLookupError:
        pass

    drained = wait_until_drained(term_grace_secs)

    if not drained:
        try:
            os.killpg(pgid, signal.SIGKILL)
            signaled_kill = True
        except ProcessLookupError:
            pass
        drained = wait_until_drained(kill_grace_secs)

    if pending_interrupt is not None:
        raise pending_interrupt

    return {
        "pgid": pgid,
        "drained": drained,
        "signaled_term": signaled_term,
        "signaled_kill": signaled_kill,
        "stray_descendants_found": stray_descendants_found,
    }


def run_owned_command_bounded(
    command: list[str],
    cwd: Path,
    env: dict[str, str],
    timeout_secs: float,
    max_stdout_bytes: int,
    max_stderr_bytes: int,
    stdout_log_path: Path | None = None,
    stderr_log_path: Path | None = None,
) -> dict[str, Any]:
    started = time.monotonic()
    deadline = started + timeout_secs
    timed_out = False
    output_limit_exceeded = False
    output_limit_stream: str | None = None
    aborted = True
    stdout_buf = bytearray()
    stderr_buf = bytearray()

    stdout_file = stdout_log_path.open("xb") if stdout_log_path is not None else None
    stderr_file = stderr_log_path.open("xb") if stderr_log_path is not None else None
    proc: subprocess.Popen[bytes] | None = None
    drain_info: dict[str, Any] = {
        "pgid": None,
        "drained": False,
        "signaled_term": False,
        "signaled_kill": False,
        "stray_descendants_found": False,
    }

    try:
        proc = subprocess.Popen(
            command,
            cwd=str(cwd),
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        if proc.stdout is None or proc.stderr is None:
            raise QualificationError("failed to open subprocess stdout/stderr pipes")
        stdout_fd = proc.stdout.fileno()
        stderr_fd = proc.stderr.fileno()
        os.set_blocking(stdout_fd, False)
        os.set_blocking(stderr_fd, False)

        streams: dict[int, dict[str, Any]] = {
            stdout_fd: {
                "name": "stdout",
                "pipe": proc.stdout,
                "buf": stdout_buf,
                "file": stdout_file,
                "limit": max_stdout_bytes,
            },
            stderr_fd: {
                "name": "stderr",
                "pipe": proc.stderr,
                "buf": stderr_buf,
                "file": stderr_file,
                "limit": max_stderr_bytes,
            },
        }

        while streams or proc.poll() is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                timed_out = True
                break
            if streams:
                ready, _, _ = select.select(list(streams.keys()), [], [], min(remaining, 0.25))
                for fd in ready:
                    stream = streams.get(fd)
                    if stream is None:
                        continue
                    try:
                        chunk = os.read(fd, READ_CHUNK_BYTES)
                    except BlockingIOError:
                        continue
                    if not chunk:
                        stream["pipe"].close()
                        del streams[fd]
                        continue
                    current_len = len(stream["buf"])
                    limit = stream["limit"]
                    if current_len + len(chunk) > limit:
                        allowed = max(limit - current_len, 0)
                        if allowed > 0:
                            piece = chunk[:allowed]
                            stream["buf"].extend(piece)
                            if stream["file"] is not None:
                                stream["file"].write(piece)
                        output_limit_exceeded = True
                        output_limit_stream = stream["name"]
                        break
                    stream["buf"].extend(chunk)
                    if stream["file"] is not None:
                        stream["file"].write(chunk)
                if output_limit_exceeded:
                    break
            else:
                try:
                    proc.wait(timeout=min(remaining, 0.25))
                except subprocess.TimeoutExpired:
                    continue
        aborted = False
    finally:
        if stdout_file is not None:
            stdout_file.close()
        if stderr_file is not None:
            stderr_file.close()
        if proc is not None:
            for pipe in (proc.stdout, proc.stderr):
                if pipe is not None and not pipe.closed:
                    try:
                        pipe.close()
                    except OSError:
                        pass
            drain_info = drain_owned_process_group(
                pgid=proc.pid,
                proc=proc,
                force_terminate=(timed_out or output_limit_exceeded or aborted),
            )

    if not drain_info["drained"]:
        raise QualificationError(
            f"owned process group {drain_info['pgid']} failed to drain after SIGTERM/SIGKILL"
        )

    elapsed_secs = round(time.monotonic() - started, 3)
    result: dict[str, Any] = {
        "command": command,
        "returncode": proc.poll() if proc is not None else None,
        "timed_out": timed_out,
        "output_limit_exceeded": output_limit_exceeded,
        "output_limit_stream": output_limit_stream,
        "elapsed_secs": elapsed_secs,
        "stdout_text": bytes(stdout_buf).decode("utf-8", errors="replace"),
        "stderr_text": bytes(stderr_buf).decode("utf-8", errors="replace"),
        "stdout_bytes": len(stdout_buf),
        "stderr_bytes": len(stderr_buf),
        "process_group_drain": drain_info,
    }
    if stdout_log_path is not None:
        result["stdout_log_sha256"] = sha256_file(stdout_log_path)
    if stderr_log_path is not None:
        result["stderr_log_sha256"] = sha256_file(stderr_log_path)
    return result


def build_sanitized_env(
    cargo_build_jobs: int,
    rustflags: str | None = None,
    cargo_target_dir: Path | None = None,
) -> dict[str, str]:
    env: dict[str, str] = {}
    for key, value in os.environ.items():
        upper = key.upper()
        if upper in {"RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTUP_TOOLCHAIN"}:
            continue
        if upper.startswith("CARGO_TARGET_") and upper.endswith("_RUSTFLAGS"):
            continue
        env[key] = value
    env["RUSTUP_TOOLCHAIN"] = PINNED_TOOLCHAIN_CHANNEL
    env["CARGO_BUILD_JOBS"] = str(cargo_build_jobs)
    env["RAYON_NUM_THREADS"] = "1"
    env["CARGO_TERM_COLOR"] = "never"
    env["NO_COLOR"] = "1"
    env["CARGO_PROFILE_DEV_DEBUG"] = "0"
    env["CARGO_PROFILE_TEST_DEBUG"] = "0"
    if cargo_target_dir is not None:
        env["CARGO_TARGET_DIR"] = str(cargo_target_dir)
    if rustflags is not None:
        env["RUSTFLAGS"] = rustflags
    return env


def run_helper_command(
    command: list[str],
    cwd: Path,
    env: dict[str, str],
    timeout_secs: int,
    max_stdout_bytes: int = MAX_HELPER_STREAM_BYTES,
    max_stderr_bytes: int = MAX_HELPER_STREAM_BYTES,
) -> dict[str, Any]:
    result = run_owned_command_bounded(
        command=command,
        cwd=cwd,
        env=env,
        timeout_secs=timeout_secs,
        max_stdout_bytes=max_stdout_bytes,
        max_stderr_bytes=max_stderr_bytes,
    )
    if result["output_limit_exceeded"]:
        raise QualificationError(
            f"helper command exceeded {result['output_limit_stream']} output budget: {command}"
        )
    return result


def snapshot_source_hashes(repo_root: Path) -> dict[str, str]:
    hashes: dict[str, str] = {}
    for rel in SNAPSHOT_RELATIVE_PATHS:
        path = repo_root / rel
        ensure_regular_non_symlink(path, rel)
        hashes[rel] = sha256_file(path)
    return hashes


def check_git_provenance(
    repo_root: Path,
    expected_commit: str | None,
    env: dict[str, str],
    timeout_secs: int,
) -> dict[str, Any]:
    rev = run_helper_command(
        ["git", "-C", str(repo_root), "--no-optional-locks", "rev-parse", "HEAD"],
        cwd=repo_root,
        env=env,
        timeout_secs=timeout_secs,
    )
    if rev["timed_out"] or rev["returncode"] != 0:
        raise QualificationError(
            f"git rev-parse HEAD failed (rc={rev['returncode']}): {rev['stderr_text'].strip()}"
        )
    head_commit = rev["stdout_text"].strip()
    if not HEX40_RE.fullmatch(head_commit):
        raise QualificationError(f"unexpected git HEAD commit format: {head_commit!r}")
    if expected_commit is not None:
        if not HEX40_RE.fullmatch(expected_commit):
            raise QualificationError(
                f"--expected-commit must be 40 lowercase hex chars, got {expected_commit!r}"
            )
        if head_commit != expected_commit:
            raise QualificationError(
                f"checked-out HEAD {head_commit} differs from expected commit {expected_commit}"
            )

    status = run_helper_command(
        [
            "git",
            "-C",
            str(repo_root),
            "--no-optional-locks",
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ],
        cwd=repo_root,
        env=env,
        timeout_secs=timeout_secs,
    )
    if status["timed_out"] or status["returncode"] != 0:
        raise QualificationError(
            f"git status failed (rc={status['returncode']}): {status['stderr_text'].strip()}"
        )
    dirty_lines = [line for line in status["stdout_text"].splitlines() if line.strip()]

    ls_files = run_helper_command(
        ["git", "-C", str(repo_root), "--no-optional-locks", "ls-files", "-v"],
        cwd=repo_root,
        env=env,
        timeout_secs=timeout_secs,
        max_stdout_bytes=MAX_GIT_LS_FILES_BYTES,
    )
    if ls_files["timed_out"] or ls_files["returncode"] != 0:
        raise QualificationError(
            f"git ls-files -v failed (rc={ls_files['returncode']}): {ls_files['stderr_text'].strip()}"
        )
    flagged_index_entries = [
        line for line in ls_files["stdout_text"].splitlines() if re.match(r"^[a-zS] ", line)
    ]

    return {
        "head_commit": head_commit,
        "expected_commit": expected_commit,
        "dirty_entries_count": len(dirty_lines),
        "dirty_entries_sample": dirty_lines[:32],
        "flagged_index_entries_count": len(flagged_index_entries),
        "flagged_index_entries_sample": flagged_index_entries[:32],
        "clean": len(dirty_lines) == 0 and len(flagged_index_entries) == 0,
    }


def load_toml_file(path: Path) -> dict[str, Any]:
    raw = path.read_text(encoding="utf-8")
    if tomllib is None:
        raise QualificationError(
            "Python 3.11+ tomllib is required to parse Cargo.toml, Cargo.lock, and rust-toolchain.toml"
        )
    parsed = tomllib.loads(raw)
    if not isinstance(parsed, dict):
        raise QualificationError(f"unexpected TOML root type in {path}")
    return parsed


def verify_candidate_repo_contracts(repo_root: Path) -> dict[str, Any]:
    toolchain_doc = load_toml_file(repo_root / "rust-toolchain.toml")
    toolchain_channel = toolchain_doc.get("toolchain", {}).get("channel")
    if toolchain_channel != PINNED_TOOLCHAIN_CHANNEL:
        raise QualificationError(
            f"rust-toolchain.toml channel mismatch: expected {PINNED_TOOLCHAIN_CHANNEL!r}, got {toolchain_channel!r}"
        )

    cargo_toml = load_toml_file(repo_root / "Cargo.toml")
    patched_path = (
        cargo_toml.get("patch", {})
        .get("crates-io", {})
        .get("curve25519-dalek", {})
        .get("path")
    )
    if patched_path != VENDOR_DALEK_REL:
        raise QualificationError(
            f"root Cargo.toml [patch.crates-io].curve25519-dalek.path mismatch: expected {VENDOR_DALEK_REL!r}, got {patched_path!r}"
        )

    cargo_lock = load_toml_file(repo_root / "Cargo.lock")
    packages = cargo_lock.get("package", [])
    dalek_entries = [
        pkg
        for pkg in packages
        if isinstance(pkg, dict) and pkg.get("name") == "curve25519-dalek"
    ]
    if len(dalek_entries) != 1:
        raise QualificationError(
            f"root Cargo.lock must contain exactly 1 curve25519-dalek package, found {len(dalek_entries)}"
        )
    dalek_pkg = dalek_entries[0]
    if dalek_pkg.get("version") != "4.1.3":
        raise QualificationError(
            f"root Cargo.lock curve25519-dalek version mismatch: expected '4.1.3', got {dalek_pkg.get('version')!r}"
        )
    if "source" in dalek_pkg or "checksum" in dalek_pkg:
        raise QualificationError(
            "root Cargo.lock curve25519-dalek must resolve from local vendored path without registry source or checksum"
        )

    field_text = (repo_root / IFMA_FIELD_REL).read_text(encoding="utf-8")
    patched_count = field_text.count(PATCHED_NEGATE_LAZY_BLOCK)
    vulnerable_count = field_text.count(VULNERABLE_NEGATE_LAZY_BLOCK)
    if patched_count != 1 or vulnerable_count != 0:
        raise QualificationError(
            f"expected exactly 1 patched negate_lazy block and 0 vulnerable blocks in {IFMA_FIELD_REL}, "
            f"found patched={patched_count}, vulnerable={vulnerable_count}"
        )

    kat_text = (repo_root / KAT_SOURCE_REL).read_text(encoding="utf-8")
    short_fn_name = PINNED_TEST_NAME.rsplit("::", 1)[-1]
    if EXPECTED_PINNED_ANSWER_HEX not in kat_text:
        raise QualificationError(
            f"{KAT_SOURCE_REL} does not contain expected pinned answer hex {EXPECTED_PINNED_ANSWER_HEX}"
        )
    if f"fn {short_fn_name}(" not in kat_text:
        raise QualificationError(
            f"{KAT_SOURCE_REL} does not declare fn {short_fn_name}("
        )
    missing_markers = [
        marker for marker in KAT_ARITHMETIC_ASSERTION_MARKERS if marker not in kat_text
    ]
    if missing_markers:
        raise QualificationError(
            f"{KAT_SOURCE_REL} is missing expected arithmetic assertion markers: {missing_markers}"
        )

    return {
        "rust_toolchain_channel": toolchain_channel,
        "cargo_toml_patch_path": patched_path,
        "cargo_lock_dalek_version": dalek_pkg.get("version"),
        "cargo_lock_dalek_vendored_without_registry_source": True,
        "kat_contains_expected_pinned_answer_hex": True,
        "kat_declares_test_fn": short_fn_name,
        "kat_arithmetic_markers_verified": list(KAT_ARITHMETIC_ASSERTION_MARKERS),
    }


def read_cpuinfo_summary() -> dict[str, Any]:
    cpuinfo_path = Path("/proc/cpuinfo")
    if not cpuinfo_path.is_file():
        return {"present": False}
    text = cpuinfo_path.read_text(encoding="utf-8", errors="replace")
    model_names: list[str] = []
    flags_set: set[str] = set()
    processor_count = 0
    for line in text.splitlines():
        if line.startswith("processor"):
            processor_count += 1
        elif line.startswith("model name"):
            parts = line.split(":", 1)
            if len(parts) == 2:
                model = parts[1].strip()
                if model and model not in model_names:
                    model_names.append(model)
        elif line.startswith("flags"):
            parts = line.split(":", 1)
            if len(parts) == 2:
                flags_set.update(parts[1].strip().split())
    tracked = ("avx2", "avx512f", "avx512vl", "avx512ifma")
    return {
        "present": True,
        "logical_processors": processor_count,
        "model_names": model_names[:4],
        "flags_observed": {flag: (flag in flags_set) for flag in tracked},
    }


def collect_toolchain_and_hardware_probe(
    work_dir: Path,
    logs_dir: Path,
    env: dict[str, str],
    probe_timeout_secs: int,
) -> tuple[dict[str, Any], dict[str, Any]]:
    uname_info = platform.uname()
    host_os = uname_info.system
    host_machine = uname_info.machine

    rustc_res = run_helper_command(
        ["rustc", "--version", "--verbose"],
        cwd=work_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
    )
    if rustc_res["timed_out"] or rustc_res["returncode"] != 0:
        raise QualificationError(
            f"rustc --version --verbose failed (rc={rustc_res['returncode']}): {rustc_res['stderr_text'].strip()}"
        )

    cargo_res = run_helper_command(
        ["cargo", "--version"],
        cwd=work_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
    )
    if cargo_res["timed_out"] or cargo_res["returncode"] != 0:
        raise QualificationError(
            f"cargo --version failed (rc={cargo_res['returncode']}): {cargo_res['stderr_text'].strip()}"
        )

    active_res = run_helper_command(
        ["rustup", "show", "active-toolchain"],
        cwd=work_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
    )
    pinned_rustc_res = run_helper_command(
        ["rustup", "run", PINNED_TOOLCHAIN_CHANNEL, "rustc", "--version", "--verbose"],
        cwd=work_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
    )
    pinned_cargo_res = run_helper_command(
        ["rustup", "run", PINNED_TOOLCHAIN_CHANNEL, "cargo", "--version"],
        cwd=work_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
    )

    rustc_lines = [line.strip() for line in rustc_res["stdout_text"].splitlines() if line.strip()]
    rustc_first = rustc_lines[0] if rustc_lines else ""
    host_triple = ""
    release_line = ""
    for line in rustc_lines:
        if line.startswith("host:"):
            host_triple = line.split(":", 1)[1].strip()
        elif line.startswith("release:"):
            release_line = line.split(":", 1)[1].strip()

    active_line = active_res["stdout_text"].strip().splitlines()[0].strip() if active_res["stdout_text"].strip() else ""
    active_token = active_line.split()[0] if active_line else ""
    expected_active_token = f"{PINNED_TOOLCHAIN_CHANNEL}-{host_triple}" if host_triple else ""
    is_nightly = ("nightly" in rustc_first) and ("nightly" in release_line)

    toolchain_info = {
        "pinned_toolchain_channel": PINNED_TOOLCHAIN_CHANNEL,
        "env_rustup_toolchain": env.get("RUSTUP_TOOLCHAIN"),
        "active_toolchain_line": active_line,
        "active_toolchain_token": active_token,
        "expected_active_toolchain_token": expected_active_token,
        "active_toolchain_matches_pin": (
            not active_res["timed_out"]
            and active_res["returncode"] == 0
            and bool(expected_active_token)
            and active_token == expected_active_token
        ),
        "matches_rustup_pinned_rustc": (
            not pinned_rustc_res["timed_out"]
            and pinned_rustc_res["returncode"] == 0
            and pinned_rustc_res["stdout_text"] == rustc_res["stdout_text"]
        ),
        "matches_rustup_pinned_cargo": (
            not pinned_cargo_res["timed_out"]
            and pinned_cargo_res["returncode"] == 0
            and pinned_cargo_res["stdout_text"] == cargo_res["stdout_text"]
        ),
        "rustc_version_verbose": rustc_lines,
        "rustc_release": release_line,
        "rustc_host": host_triple,
        "rustc_is_nightly": is_nightly,
        "cargo_version": cargo_res["stdout_text"].strip(),
    }

    probe_dir = create_exclusive_dir(work_dir / "cpu-probe", "cpu probe directory", 0o700)
    probe_rs = probe_dir / "probe.rs"
    probe_bin = probe_dir / "cpu_feature_probe"
    probe_rs.write_text(CPU_PROBE_RUST_SOURCE, encoding="utf-8")

    compile_result = run_owned_command_bounded(
        command=["rustc", "--edition=2021", "-O", "-o", str(probe_bin), str(probe_rs)],
        cwd=probe_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
        max_stdout_bytes=MAX_HELPER_STREAM_BYTES,
        max_stderr_bytes=MAX_HELPER_STREAM_BYTES,
        stdout_log_path=logs_dir / "00-cpu-probe-compile.stdout.log",
        stderr_log_path=logs_dir / "00-cpu-probe-compile.stderr.log",
    )
    if (
        compile_result["timed_out"]
        or compile_result["output_limit_exceeded"]
        or compile_result["returncode"] != 0
    ):
        raise QualificationError(
            "failed to compile Rust CPU feature probe "
            f"(rc={compile_result['returncode']}, timed_out={compile_result['timed_out']}, "
            f"output_limit_exceeded={compile_result['output_limit_exceeded']})"
        )

    probe_result = run_owned_command_bounded(
        command=[str(probe_bin)],
        cwd=probe_dir,
        env=env,
        timeout_secs=probe_timeout_secs,
        max_stdout_bytes=MAX_HELPER_STREAM_BYTES,
        max_stderr_bytes=MAX_HELPER_STREAM_BYTES,
        stdout_log_path=logs_dir / "00-cpu-probe-run.stdout.log",
        stderr_log_path=logs_dir / "00-cpu-probe-run.stderr.log",
    )
    if (
        probe_result["timed_out"]
        or probe_result["output_limit_exceeded"]
        or probe_result["returncode"] != 0
    ):
        raise QualificationError(
            "Rust CPU feature probe failed "
            f"(rc={probe_result['returncode']}, timed_out={probe_result['timed_out']}, "
            f"output_limit_exceeded={probe_result['output_limit_exceeded']}): "
            f"{probe_result['stderr_text'].strip()}"
        )

    try:
        probe_data = json.loads(probe_result["stdout_text"].strip())
    except json.JSONDecodeError as error:
        raise QualificationError(
            f"Rust CPU feature probe emitted invalid JSON: {probe_result['stdout_text']!r}"
        ) from error

    required_bool_keys = ("avx2", "avx512f", "avx512vl", "avx512ifma")
    if (
        not isinstance(probe_data, dict)
        or not isinstance(probe_data.get("target_arch"), str)
        or any(not isinstance(probe_data.get(key), bool) for key in required_bool_keys)
    ):
        raise QualificationError(f"unexpected Rust CPU feature probe schema: {probe_data!r}")

    hardware_info = {
        "system": host_os,
        "release": uname_info.release,
        "machine": host_machine,
        "cpuinfo": read_cpuinfo_summary(),
        "probe": probe_data,
        "probe_elapsed_secs": probe_result["elapsed_secs"],
        "probe_compile_stdout_log": "logs/00-cpu-probe-compile.stdout.log",
        "probe_compile_stderr_log": "logs/00-cpu-probe-compile.stderr.log",
        "probe_run_stdout_log": "logs/00-cpu-probe-run.stdout.log",
        "probe_run_stderr_log": "logs/00-cpu-probe-run.stderr.log",
    }
    return toolchain_info, hardware_info


def validate_toolchain_and_hardware(
    toolchain_info: dict[str, Any],
    hardware_info: dict[str, Any],
) -> None:
    host_os = hardware_info["system"]
    host_machine = hardware_info["machine"]
    probe_data = hardware_info["probe"]
    host_triple = toolchain_info["rustc_host"]
    rustc_lines = toolchain_info["rustc_version_verbose"]
    rustc_first = rustc_lines[0] if rustc_lines else ""

    if host_os != "Linux" or host_machine != "x86_64":
        raise QualificationError(
            f"curve25519 IFMA qualification requires Linux x86_64 host, observed {host_os}/{host_machine}"
        )
    if toolchain_info["env_rustup_toolchain"] != PINNED_TOOLCHAIN_CHANNEL:
        raise QualificationError(
            f"RUSTUP_TOOLCHAIN must be pinned to {PINNED_TOOLCHAIN_CHANNEL!r}, got {toolchain_info['env_rustup_toolchain']!r}"
        )
    if toolchain_info["rustc_is_nightly"] is not True:
        raise QualificationError(
            f"curve25519 IFMA qualification requires nightly rustc, observed {rustc_first!r}"
        )
    if not (host_triple.startswith("x86_64-") and "linux" in host_triple):
        raise QualificationError(
            f"curve25519 IFMA qualification requires x86_64 Linux rustc host, observed {host_triple!r}"
        )
    if toolchain_info["active_toolchain_matches_pin"] is not True:
        raise QualificationError(
            f"rustup active toolchain {toolchain_info['active_toolchain_token']!r} does not match pinned "
            f"{toolchain_info['expected_active_toolchain_token']!r}"
        )
    if toolchain_info["matches_rustup_pinned_rustc"] is not True:
        raise QualificationError(
            f"rustc on PATH does not match rustup run {PINNED_TOOLCHAIN_CHANNEL} rustc"
        )
    if toolchain_info["matches_rustup_pinned_cargo"] is not True:
        raise QualificationError(
            f"cargo on PATH does not match rustup run {PINNED_TOOLCHAIN_CHANNEL} cargo"
        )
    if (
        probe_data["target_arch"] != "x86_64"
        or probe_data["avx512ifma"] is not True
        or probe_data["avx512vl"] is not True
    ):
        raise QualificationError(
            "runner CPU lacks required avx512ifma+avx512vl hardware support "
            f"(probe={probe_data}); refusing to claim IFMA qualification"
        )


def safe_extract_tar(archive_path: Path, dest_dir: Path) -> None:
    resolved_dest = dest_dir.resolve()
    with tarfile.open(archive_path, mode="r:") as archive:
        members = archive.getmembers()
        for member in members:
            member_path = Path(member.name)
            if member_path.is_absolute() or ".." in member_path.parts:
                raise QualificationError(f"unsafe path in git archive: {member.name!r}")
            if member.isdev() or member.isfifo():
                raise QualificationError(f"unsupported special file in git archive: {member.name!r}")
            target = (resolved_dest / member_path).resolve()
            if target != resolved_dest and resolved_dest not in target.parents:
                raise QualificationError(f"archive member escapes destination: {member.name!r}")
            if member.issym() or member.islnk():
                link_target = Path(member.linkname)
                if link_target.is_absolute():
                    raise QualificationError(
                        f"absolute link target in git archive: {member.name!r} -> {member.linkname!r}"
                    )
                resolved_link = (target.parent / link_target).resolve()
                if resolved_link != resolved_dest and resolved_dest not in resolved_link.parents:
                    raise QualificationError(
                        f"archive link escapes destination: {member.name!r} -> {member.linkname!r}"
                    )
        for member in members:
            if hasattr(tarfile, "data_filter"):
                archive.extract(member, path=resolved_dest, filter="data")
            else:
                archive.extract(member, path=resolved_dest)


def materialize_disposable_candidate(
    repo_root: Path,
    work_dir: Path,
    env: dict[str, str],
    timeout_secs: int,
) -> Path:
    candidate_dir = create_exclusive_dir(
        work_dir / "candidate",
        "disposable candidate directory",
        0o755,
    )
    archive_path = work_dir / "candidate.tar"
    arch_res = run_helper_command(
        [
            "git",
            "-C",
            str(repo_root),
            "--no-optional-locks",
            "archive",
            "--format=tar",
            "--output",
            str(archive_path),
            "HEAD",
        ],
        cwd=repo_root,
        env=env,
        timeout_secs=timeout_secs,
    )
    if arch_res["timed_out"] or arch_res["returncode"] != 0:
        raise QualificationError(
            f"git archive HEAD failed (rc={arch_res['returncode']}, timed_out={arch_res['timed_out']}): "
            f"{arch_res['stderr_text'].strip()}"
        )
    try:
        safe_extract_tar(archive_path, candidate_dir)
    finally:
        if archive_path.exists():
            archive_path.unlink()

    orig_field = (repo_root / IFMA_FIELD_REL).resolve()
    disp_field = (candidate_dir / IFMA_FIELD_REL).resolve()
    ensure_regular_non_symlink(disp_field, "disposable ifma field.rs")
    if os.path.samefile(orig_field, disp_field):
        raise QualificationError("disposable ifma field.rs resolves to the original checkout file")
    if sha256_file(orig_field) != sha256_file(disp_field):
        raise QualificationError("disposable ifma field.rs hash differs from original checkout")
    return candidate_dir


def parse_libtest_output(
    stdout_text: str,
    stderr_text: str,
    test_name: str,
    expected_vendor_dalek_dir: Path,
) -> dict[str, Any]:
    clean_stdout = strip_ansi(stdout_text)
    clean_stderr = strip_ansi(stderr_text)
    combined = f"{clean_stderr}\n{clean_stdout}"
    running_counts = [int(match.group(1)) for match in RUNNING_TEST_RE.finditer(clean_stdout)]
    ok_re = re.compile(rf"(?m)^test {re.escape(test_name)} \.\.\. ok$")
    failed_re = re.compile(rf"(?m)^test {re.escape(test_name)} \.\.\. FAILED$")
    named_ok_count = len(ok_re.findall(clean_stdout))
    named_failed_count = len(failed_re.findall(clean_stdout))
    result_matches = [
        {
            "status": m.group(1),
            "passed": int(m.group(2)),
            "failed": int(m.group(3)),
            "ignored": int(m.group(4)),
            "measured": int(m.group(5)),
            "filtered_out": int(m.group(6)),
        }
        for m in TEST_RESULT_RE.finditer(clean_stdout)
    ]
    expected_vendor_str = str(expected_vendor_dalek_dir.resolve())
    compiling_exact_vendor_re = re.compile(
        rf"(?m)^\s*Compiling curve25519-dalek v4\.1\.3 \({re.escape(expected_vendor_str)}\)\s*$"
    )
    compiling_dalek_count = len(COMPILING_DALEK_RE.findall(clean_stderr))
    compiling_disposable_vendor_count = len(compiling_exact_vendor_re.findall(clean_stderr))
    failures_section_match = bool(
        re.search(rf"(?ms)^failures:\s*\n\s+{re.escape(test_name)}\s*$", clean_stdout)
    )
    kat_panic_re = re.compile(
        rf"^thread '{re.escape(test_name)}'(?: \([^)\n]+\))? panicked at [^\n]*{re.escape(KAT_SOURCE_REL)}:\d+:\d+:$"
    )
    any_named_panic_re = re.compile(
        rf"^thread '{re.escape(test_name)}'(?: \([^)\n]+\))? panicked at .*$"
    )
    named_thread_panic_count = 0
    named_kat_source_panic_count = 0
    matched_arithmetic_markers: list[str] = []
    matched_forbidden_setup_markers: list[str] = []
    assertion_excerpt: list[str] = []

    lines = combined.splitlines()
    for idx, line in enumerate(lines):
        if not any_named_panic_re.match(line):
            continue
        named_thread_panic_count += 1
        body_lines: list[str] = []
        for offset in range(1, 13):
            if idx + offset >= len(lines):
                break
            candidate = lines[idx + offset]
            if not candidate.strip() or candidate.startswith("note: run with "):
                break
            body_lines.append(candidate)
        panic_block = "\n".join(body_lines)
        assertion_excerpt.append(line.strip())
        assertion_excerpt.extend(item.strip() for item in body_lines[:6])
        for forbidden in KAT_FORBIDDEN_SETUP_PANIC_MARKERS:
            if forbidden in panic_block and forbidden not in matched_forbidden_setup_markers:
                matched_forbidden_setup_markers.append(forbidden)
        if kat_panic_re.match(line):
            named_kat_source_panic_count += 1
            for marker in KAT_ARITHMETIC_ASSERTION_MARKERS:
                if marker not in panic_block:
                    continue
                if marker == KAT_PRODUCED_MARKER and f", expected {EXPECTED_PINNED_ANSWER_HEX}" not in panic_block:
                    continue
                if marker not in matched_arithmetic_markers:
                    matched_arithmetic_markers.append(marker)

    return {
        "running_counts": running_counts,
        "named_ok_count": named_ok_count,
        "named_failed_count": named_failed_count,
        "result_summaries": result_matches,
        "compiling_dalek_count": compiling_dalek_count,
        "compiling_disposable_vendor_count": compiling_disposable_vendor_count,
        "failures_section_lists_test": failures_section_match,
        "named_thread_panic_count": named_thread_panic_count,
        "named_kat_source_panic_count": named_kat_source_panic_count,
        "matched_arithmetic_markers": matched_arithmetic_markers,
        "matched_forbidden_setup_markers": matched_forbidden_setup_markers,
        "assertion_excerpt": assertion_excerpt[:12],
    }


def is_single_pass_qualified(run_result: dict[str, Any], parsed: dict[str, Any]) -> bool:
    if (
        run_result["timed_out"]
        or run_result["output_limit_exceeded"]
        or not run_result["process_group_drain"]["drained"]
        or run_result["returncode"] != 0
    ):
        return False
    if (
        parsed["compiling_disposable_vendor_count"] < 1
        or parsed["compiling_dalek_count"] != parsed["compiling_disposable_vendor_count"]
    ):
        return False
    if parsed["running_counts"] != [1]:
        return False
    if parsed["named_ok_count"] != 1 or parsed["named_failed_count"] != 0:
        return False
    if parsed["named_thread_panic_count"] != 0 or parsed["failures_section_lists_test"]:
        return False
    summaries = parsed["result_summaries"]
    if len(summaries) != 1:
        return False
    first = summaries[0]
    return (
        first["status"] == "ok"
        and first["passed"] == 1
        and first["failed"] == 0
        and first["ignored"] == 0
        and first["measured"] == 0
    )


def is_negative_control_qualified(run_result: dict[str, Any], parsed: dict[str, Any]) -> bool:
    if (
        run_result["timed_out"]
        or run_result["output_limit_exceeded"]
        or not run_result["process_group_drain"]["drained"]
        or run_result["returncode"] != 101
    ):
        return False
    if (
        parsed["compiling_disposable_vendor_count"] < 1
        or parsed["compiling_dalek_count"] != parsed["compiling_disposable_vendor_count"]
    ):
        return False
    if parsed["running_counts"] != [1]:
        return False
    if parsed["named_ok_count"] != 0 or parsed["named_failed_count"] != 1:
        return False
    if not parsed["failures_section_lists_test"]:
        return False
    if parsed["named_thread_panic_count"] != 1 or parsed["named_kat_source_panic_count"] != 1:
        return False
    if len(parsed["matched_arithmetic_markers"]) < 1:
        return False
    if len(parsed["matched_forbidden_setup_markers"]) != 0:
        return False
    summaries = parsed["result_summaries"]
    if len(summaries) != 1:
        return False
    first = summaries[0]
    return (
        first["status"] == "FAILED"
        and first["passed"] == 0
        and first["failed"] == 1
        and first["ignored"] == 0
        and first["measured"] == 0
    )


def mutate_disposable_field_to_vulnerable(
    candidate_dir: Path,
    repo_root: Path,
) -> tuple[bytes, str]:
    disposable_field = candidate_dir / IFMA_FIELD_REL
    ensure_regular_non_symlink(disposable_field, "disposable ifma field.rs")
    if os.path.samefile(disposable_field, repo_root / IFMA_FIELD_REL):
        raise QualificationError("refusing to mutate original checkout ifma field.rs")
    original_bytes = disposable_field.read_bytes()
    text = original_bytes.decode("utf-8")
    if text.count(PATCHED_NEGATE_LAZY_BLOCK) != 1 or text.count(VULNERABLE_NEGATE_LAZY_BLOCK) != 0:
        raise QualificationError(
            "disposable ifma field.rs did not match exact expected patched negate_lazy block"
        )
    mutated_text = text.replace(PATCHED_NEGATE_LAZY_BLOCK, VULNERABLE_NEGATE_LAZY_BLOCK, 1)
    mutated_bytes = mutated_text.encode("utf-8")
    mutated_sha = hashlib.sha256(mutated_bytes).hexdigest()
    if mutated_sha != CANONICAL_4_1_3_FIELD_SHA256:
        raise QualificationError(
            "reverted disposable ifma field.rs SHA-256 mismatch against canonical 4.1.3: "
            f"expected {CANONICAL_4_1_3_FIELD_SHA256}, got {mutated_sha}"
        )
    disposable_field.write_bytes(mutated_bytes)
    return original_bytes, mutated_sha


def run_kat_case(
    case_name: str,
    candidate_dir: Path,
    work_dir: Path,
    logs_dir: Path,
    log_prefix: str,
    rustflags: str | None,
    cargo_build_jobs: int,
    step_timeout_secs: int,
    expect_negative_control: bool,
) -> dict[str, Any]:
    target_dir = create_exclusive_dir(
        work_dir / f"target-{case_name}",
        f"{case_name} cargo target directory",
        0o755,
    )
    field_sha = sha256_file(candidate_dir / IFMA_FIELD_REL)
    edwards_sha = sha256_file(candidate_dir / IFMA_EDWARDS_REL)
    env = build_sanitized_env(
        cargo_build_jobs=cargo_build_jobs,
        rustflags=rustflags,
        cargo_target_dir=target_dir,
    )
    command = [
        "cargo",
        "test",
        "-p",
        "arc-crypto",
        "--lib",
        "--locked",
        PINNED_TEST_NAME,
        "--",
        "--exact",
        "--nocapture",
        "--test-threads=1",
    ]
    stdout_log_name = f"{log_prefix}.stdout.log"
    stderr_log_name = f"{log_prefix}.stderr.log"
    stdout_log_path = logs_dir / stdout_log_name
    stderr_log_path = logs_dir / stderr_log_name
    target_cleanup_error: str | None = None
    try:
        run_result = run_owned_command_bounded(
            command=command,
            cwd=candidate_dir,
            env=env,
            timeout_secs=step_timeout_secs,
            max_stdout_bytes=MAX_KAT_STREAM_BYTES,
            max_stderr_bytes=MAX_KAT_STREAM_BYTES,
            stdout_log_path=stdout_log_path,
            stderr_log_path=stderr_log_path,
        )
    finally:
        if target_dir.exists():
            try:
                shutil.rmtree(target_dir)
            except OSError as exc:
                target_cleanup_error = f"failed to remove {target_dir}: {exc}"

    parsed = parse_libtest_output(
        run_result["stdout_text"],
        run_result["stderr_text"],
        PINNED_TEST_NAME,
        candidate_dir / VENDOR_DALEK_REL,
    )
    if expect_negative_control:
        qualified = is_negative_control_qualified(run_result, parsed)
        expected_outcome = "kat_arithmetic_assertion_failure_1_failed"
    else:
        qualified = is_single_pass_qualified(run_result, parsed)
        expected_outcome = "pass_1_passed"

    return {
        "case": case_name,
        "expected_outcome": expected_outcome,
        "qualified": qualified,
        "effective_rustflags": rustflags,
        "effective_rustup_toolchain": env["RUSTUP_TOOLCHAIN"],
        "effective_cargo_build_jobs": cargo_build_jobs,
        "effective_rayon_num_threads": 1,
        "command": command,
        "disposable_ifma_field_sha256": field_sha,
        "disposable_ifma_edwards_sha256": edwards_sha,
        "returncode": run_result["returncode"],
        "timed_out": run_result["timed_out"],
        "output_limit_exceeded": run_result["output_limit_exceeded"],
        "output_limit_stream": run_result["output_limit_stream"],
        "process_group_drain": run_result["process_group_drain"],
        "elapsed_secs": run_result["elapsed_secs"],
        "parsed_libtest": parsed,
        "target_cleanup_error": target_cleanup_error,
        "stdout_log_file": f"logs/{stdout_log_name}",
        "stdout_log_bytes": run_result["stdout_bytes"],
        "stdout_log_sha256": run_result["stdout_log_sha256"],
        "stderr_log_file": f"logs/{stderr_log_name}",
        "stderr_log_bytes": run_result["stderr_bytes"],
        "stderr_log_sha256": run_result["stderr_log_sha256"],
        "stdout_excerpt": bound_excerpt(strip_ansi(run_result["stdout_text"])),
        "stderr_excerpt": bound_excerpt(strip_ansi(run_result["stderr_text"])),
    }


def write_exclusive_json(path: Path, payload: dict[str, Any]) -> None:
    encoded = json.dumps(payload, indent=2, sort_keys=False) + "\n"
    with path.open("x", encoding="utf-8") as handle:
        handle.write(encoded)


def write_output_sha256sums(output_dir: Path) -> Path:
    entries: list[str] = []
    for file_path in sorted(output_dir.rglob("*")):
        if not file_path.is_file() or file_path.is_symlink():
            continue
        rel = file_path.relative_to(output_dir).as_posix()
        if rel == "SHA256SUMS":
            continue
        entries.append(f"{sha256_file(file_path)}  {rel}\n")
    sums_path = output_dir / "SHA256SUMS"
    with sums_path.open("x", encoding="utf-8") as handle:
        handle.writelines(entries)
    return sums_path


def parse_args(argv: list[str]) -> argparse.Namespace:
    default_repo = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(
        description="Remote Linux x86_64 AVX-512 IFMA hardware qualification for curve25519-dalek 4.1.3 backport."
    )
    parser.add_argument("--repo-root", type=Path, default=default_repo)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--work-dir", type=Path, default=None)
    parser.add_argument("--expected-commit", type=str, default=None)
    parser.add_argument("--test-name", type=str, default=PINNED_TEST_NAME)
    parser.add_argument(
        "--expected-toolchain-channel",
        type=str,
        default=PINNED_TOOLCHAIN_CHANNEL,
    )
    parser.add_argument("--step-timeout-seconds", type=int, default=600)
    parser.add_argument("--probe-timeout-seconds", type=int, default=120)
    parser.add_argument("--cargo-build-jobs", type=int, default=1)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    if args.step_timeout_seconds <= 0 or args.probe_timeout_seconds <= 0:
        raise SystemExit("timeouts must be positive integers")
    if args.cargo_build_jobs != 1:
        raise SystemExit("--cargo-build-jobs must be 1 for single-worker qualification")
    if args.test_name != PINNED_TEST_NAME:
        raise SystemExit(
            f"refusing non-pinned --test-name {args.test_name!r}; expected exact {PINNED_TEST_NAME!r}"
        )
    if args.expected_toolchain_channel != PINNED_TOOLCHAIN_CHANNEL:
        raise SystemExit(
            "refusing non-pinned --expected-toolchain-channel "
            f"{args.expected_toolchain_channel!r}; expected exact {PINNED_TOOLCHAIN_CHANNEL!r}"
        )

    started_monotonic = time.monotonic()
    started_utc = utc_now()
    repo_root = args.repo_root.resolve()
    ensure_dir_non_symlink(repo_root, "repo root")

    if paths_overlap(repo_root, args.output_dir):
        raise SystemExit("--output-dir must be outside --repo-root")

    output_dir = create_exclusive_dir(args.output_dir, "output directory", 0o755)
    logs_dir = create_exclusive_dir(output_dir / "logs", "logs directory", 0o755)

    work_dir: Path | None = None
    candidate_dir: Path | None = None
    patched_field_bytes: bytes | None = None
    mutated_disposable_field = False
    errors: list[str] = []
    cleanup_errors: list[str] = []
    interrupted_signal: int | None = None
    interrupted_signal_name: str | None = None

    git_before: dict[str, Any] | None = None
    git_after: dict[str, Any] | None = None
    contracts: dict[str, Any] | None = None
    source_hashes_before: dict[str, str] | None = None
    source_hashes_after: dict[str, str] | None = None
    toolchain_info: dict[str, Any] | None = None
    hardware_info: dict[str, Any] | None = None
    disposable_field_hashes: dict[str, Any] = {
        "patched": None,
        "vulnerable": None,
        "restored": None,
        "canonical_4_1_3_expected": CANONICAL_4_1_3_FIELD_SHA256,
        "matches_canonical_4_1_3_field_sha256": False,
    }
    cases: dict[str, dict[str, Any]] = {}
    restored_disposable_field_verified = False
    disposable_work_dir_removed = False
    original_checkout_untouched = False

    base_env = build_sanitized_env(cargo_build_jobs=args.cargo_build_jobs)

    with TerminationSignalGuard() as signal_guard:
        try:
            if args.work_dir is not None:
                if paths_overlap(repo_root, args.work_dir) or paths_overlap(output_dir, args.work_dir):
                    raise QualificationError(
                        "--work-dir must not overlap --repo-root or --output-dir"
                    )
                work_dir = create_exclusive_dir(args.work_dir, "work directory", 0o700)
            else:
                runner_temp_raw = os.environ.get("RUNNER_TEMP", "").strip()
                if not runner_temp_raw:
                    raise QualificationError(
                        "either --work-dir or RUNNER_TEMP must be set for isolated qualification"
                    )
                runner_temp = Path(runner_temp_raw).resolve()
                ensure_dir_non_symlink(runner_temp, "RUNNER_TEMP")
                created = Path(
                    tempfile.mkdtemp(prefix="arc-curve25519-backport-", dir=str(runner_temp))
                ).resolve()
                if paths_overlap(repo_root, created) or paths_overlap(output_dir, created):
                    shutil.rmtree(created)
                    raise QualificationError("RUNNER_TEMP work directory overlaps repo or output")
                work_dir = created

            git_before = check_git_provenance(
                repo_root=repo_root,
                expected_commit=args.expected_commit,
                env=base_env,
                timeout_secs=args.probe_timeout_seconds,
            )
            if not git_before["clean"]:
                raise QualificationError(
                    "original checkout is dirty or has flagged git index entries; refusing to qualify"
                )

            source_hashes_before = snapshot_source_hashes(repo_root)
            contracts = verify_candidate_repo_contracts(repo_root=repo_root)

            toolchain_info, hardware_info = collect_toolchain_and_hardware_probe(
                work_dir=work_dir,
                logs_dir=logs_dir,
                env=base_env,
                probe_timeout_secs=args.probe_timeout_seconds,
            )
            validate_toolchain_and_hardware(toolchain_info, hardware_info)

            candidate_dir = materialize_disposable_candidate(
                repo_root=repo_root,
                work_dir=work_dir,
                env=base_env,
                timeout_secs=args.probe_timeout_seconds,
            )
            disposable_field_hashes["patched"] = sha256_file(candidate_dir / IFMA_FIELD_REL)

            case_1 = run_kat_case(
                case_name="patched_default_nightly",
                candidate_dir=candidate_dir,
                work_dir=work_dir,
                logs_dir=logs_dir,
                log_prefix="01-patched-default-nightly",
                rustflags=None,
                cargo_build_jobs=args.cargo_build_jobs,
                step_timeout_secs=args.step_timeout_seconds,
                expect_negative_control=False,
            )
            cases["patched_default_nightly"] = case_1
            if not case_1["qualified"]:
                raise QualificationError(
                    "Case 1 (patched default nightly) did not qualify with exact 1 passing test"
                )

            patched_field_bytes, vulnerable_sha = mutate_disposable_field_to_vulnerable(
                candidate_dir=candidate_dir,
                repo_root=repo_root,
            )
            mutated_disposable_field = True
            disposable_field_hashes["vulnerable"] = vulnerable_sha
            disposable_field_hashes["matches_canonical_4_1_3_field_sha256"] = (
                vulnerable_sha == CANONICAL_4_1_3_FIELD_SHA256
            )

            case_2 = run_kat_case(
                case_name="vulnerable_default_nightly_negative_control",
                candidate_dir=candidate_dir,
                work_dir=work_dir,
                logs_dir=logs_dir,
                log_prefix="02-vulnerable-default-nightly-negative-control",
                rustflags=None,
                cargo_build_jobs=args.cargo_build_jobs,
                step_timeout_secs=args.step_timeout_seconds,
                expect_negative_control=True,
            )
            cases["vulnerable_default_nightly_negative_control"] = case_2
            if not case_2["qualified"]:
                raise QualificationError(
                    "Case 2 (vulnerable default nightly negative control) did not fail with exact KAT arithmetic assertion"
                )

            if sha256_file(candidate_dir / IFMA_FIELD_REL) != CANONICAL_4_1_3_FIELD_SHA256:
                raise QualificationError(
                    "disposable ifma field.rs changed unexpectedly before Case 3"
                )

            case_3 = run_kat_case(
                case_name="vulnerable_serial_reference",
                candidate_dir=candidate_dir,
                work_dir=work_dir,
                logs_dir=logs_dir,
                log_prefix="03-vulnerable-serial-reference",
                rustflags=SERIAL_RUSTFLAGS,
                cargo_build_jobs=args.cargo_build_jobs,
                step_timeout_secs=args.step_timeout_seconds,
                expect_negative_control=False,
            )
            cases["vulnerable_serial_reference"] = case_3
            if not case_3["qualified"]:
                raise QualificationError(
                    "Case 3 (vulnerable explicit serial reference) did not qualify with exact 1 passing test"
                )
        except QualificationInterrupted as exc:
            interrupted_signal = exc.signum
            interrupted_signal_name = exc.signal_name
            errors.append(str(exc))
        except EXPECTED_QUALIFICATION_ERRORS as exc:
            errors.append(f"{type(exc).__name__}: {exc}")
        finally:
            signal_guard.enter_cleanup()
            if mutated_disposable_field and candidate_dir is not None and patched_field_bytes is not None:
                try:
                    disposable_field = candidate_dir / IFMA_FIELD_REL
                    disposable_field.write_bytes(patched_field_bytes)
                    restored_sha = sha256_file(disposable_field)
                    disposable_field_hashes["restored"] = restored_sha
                    restored_disposable_field_verified = (
                        restored_sha == disposable_field_hashes["patched"]
                    )
                    if not restored_disposable_field_verified:
                        cleanup_errors.append(
                            f"restored disposable field.rs hash mismatch: expected {disposable_field_hashes['patched']}, got {restored_sha}"
                        )
                except CLEANUP_ERRORS as exc:
                    cleanup_errors.append(f"failed to restore disposable field.rs: {exc}")
            elif not mutated_disposable_field:
                restored_disposable_field_verified = True

            if work_dir is not None:
                try:
                    if work_dir.exists():
                        shutil.rmtree(work_dir)
                    disposable_work_dir_removed = not work_dir.exists()
                except CLEANUP_ERRORS as exc:
                    cleanup_errors.append(f"failed to remove disposable work_dir: {exc}")
            else:
                disposable_work_dir_removed = True

            if source_hashes_before is not None and git_before is not None:
                try:
                    source_hashes_after = snapshot_source_hashes(repo_root)
                    git_after = check_git_provenance(
                        repo_root=repo_root,
                        expected_commit=args.expected_commit,
                        env=base_env,
                        timeout_secs=args.probe_timeout_seconds,
                    )
                    original_checkout_untouched = (
                        source_hashes_after == source_hashes_before
                        and git_after["head_commit"] == git_before["head_commit"]
                        and git_after["clean"] is True
                    )
                    if not original_checkout_untouched:
                        cleanup_errors.append(
                            "original checkout hashes or git status changed during qualification"
                        )
                except CLEANUP_ERRORS as exc:
                    cleanup_errors.append(f"failed post-run original checkout verification: {exc}")

            for case_data in cases.values():
                if case_data.get("target_cleanup_error"):
                    cleanup_errors.append(str(case_data["target_cleanup_error"]))

    if interrupted_signal is None and signal_guard.received_signal is not None:
        interrupted_signal = signal_guard.received_signal
        interrupted_signal_name = signal_guard.received_signal_name

    all_three_cases_qualified = (
        len(cases) == 3
        and cases.get("patched_default_nightly", {}).get("qualified") is True
        and cases.get("vulnerable_default_nightly_negative_control", {}).get("qualified") is True
        and cases.get("vulnerable_serial_reference", {}).get("qualified") is True
    )
    toolchain_pinned_qualified = (
        isinstance(toolchain_info, dict)
        and toolchain_info.get("env_rustup_toolchain") == PINNED_TOOLCHAIN_CHANNEL
        and toolchain_info.get("active_toolchain_matches_pin") is True
        and toolchain_info.get("matches_rustup_pinned_rustc") is True
        and toolchain_info.get("matches_rustup_pinned_cargo") is True
    )
    hardware_ifma_qualified = (
        isinstance(hardware_info, dict)
        and hardware_info.get("system") == "Linux"
        and hardware_info.get("machine") == "x86_64"
        and hardware_info.get("probe", {}).get("target_arch") == "x86_64"
        and hardware_info.get("probe", {}).get("avx512ifma") is True
        and hardware_info.get("probe", {}).get("avx512vl") is True
    )
    overall_pass = (
        not errors
        and not cleanup_errors
        and interrupted_signal is None
        and git_before is not None
        and git_before.get("clean") is True
        and toolchain_pinned_qualified
        and hardware_ifma_qualified
        and disposable_field_hashes["matches_canonical_4_1_3_field_sha256"] is True
        and all_three_cases_qualified
        and restored_disposable_field_verified is True
        and disposable_work_dir_removed is True
        and original_checkout_untouched is True
    )

    summary = {
        "schema": SCHEMA_VERSION,
        "pass": overall_pass,
        "started_utc": started_utc,
        "finished_utc": utc_now(),
        "total_elapsed_secs": round(time.monotonic() - started_monotonic, 3),
        "repository": os.environ.get("GITHUB_REPOSITORY"),
        "workflow_run_id": os.environ.get("GITHUB_RUN_ID"),
        "workflow_run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"),
        "candidate_commit": git_before["head_commit"] if git_before else None,
        "expected_commit": args.expected_commit,
        "test_name": PINNED_TEST_NAME,
        "expected_pinned_answer_hex": EXPECTED_PINNED_ANSWER_HEX,
        "git_before": git_before,
        "git_after": git_after,
        "contracts": contracts,
        "toolchain": toolchain_info,
        "hardware": hardware_info,
        "source_hashes_before": source_hashes_before,
        "source_hashes_after": source_hashes_after,
        "disposable_field_hashes": disposable_field_hashes,
        "cases": cases,
        "cleanup": {
            "mutated_disposable_field": mutated_disposable_field,
            "restored_disposable_field_verified": restored_disposable_field_verified,
            "disposable_work_dir_removed": disposable_work_dir_removed,
            "original_checkout_untouched": original_checkout_untouched,
            "cleanup_errors": cleanup_errors,
        },
        "interrupted_signal": interrupted_signal_name,
        "errors": errors,
    }

    summary_path = output_dir / "summary.json"
    write_exclusive_json(summary_path, summary)
    sums_path = write_output_sha256sums(output_dir)
    print(
        json.dumps(
            {
                "pass": overall_pass,
                "candidate_commit": summary["candidate_commit"],
                "toolchain_pinned": toolchain_pinned_qualified,
                "hardware_probe": (hardware_info or {}).get("probe"),
                "cases": {
                    name: {
                        "qualified": data.get("qualified"),
                        "returncode": data.get("returncode"),
                        "output_limit_exceeded": data.get("output_limit_exceeded"),
                        "elapsed_secs": data.get("elapsed_secs"),
                        "effective_rustflags": data.get("effective_rustflags"),
                    }
                    for name, data in cases.items()
                },
                "cleanup": summary["cleanup"],
                "errors": errors,
                "summary_path": str(summary_path),
                "sha256sums_path": str(sums_path),
            },
            indent=2,
        )
    )

    if interrupted_signal is not None:
        return 128 + interrupted_signal
    return 0 if overall_pass else 1


if __name__ == "__main__":
    raise SystemExit(main())
