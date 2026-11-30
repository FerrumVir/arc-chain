#!/usr/bin/env python3
from __future__ import annotations

import argparse
from contextlib import nullcontext
from dataclasses import dataclass
import errno
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from typing import Any, Callable
from urllib.parse import urlparse


QUALIFICATION_DIR = Path(__file__).resolve().parent
if str(QUALIFICATION_DIR) not in sys.path:
    sys.path.insert(0, str(QUALIFICATION_DIR))

import qualify_worker_startup as worker_qual


OBSERVER_QUALIFICATION_SCHEMA = "arc.qualification.observer-model-policy.v1"
OBSERVER_SCOPE_NOTE = (
    "Isolated GitHub runner observer model-autodiscovery guard qualification only; "
    "no inference was executed, this is pre-release candidate evidence, and neither "
    "this report nor worker-startup qualification proves 100 connected operators or "
    "deployed fleet activation."
)

DEFAULT_MODEL_RELATIVE_PATH = Path(".arc-models") / "llama2-7b.gguf"
DEFAULT_DISCOVERY_CANDIDATES = (
    "./llama2-7b.gguf",
    "./llama-2-7b.Q4_K_M.gguf",
    "/opt/arc/llama2-7b.gguf",
    "/var/lib/arc/llama2-7b.gguf",
)
MODEL_SUFFIXES = (".gguf", ".gguf.partial", ".arc-int8")
FORBIDDEN_OBSERVER_CLI_FLAGS = (
    "--model",
    "--full-integer-worker",
    "--community",
    "--community-mode",
    "--community-shard-worker",
    "--community-shard-coordinator",
    "--shard-range",
    "--shard-start",
    "--shard-end",
    "--tokenizer-only",
    "--auto-shard-join",
)

OBSERVER_REQUIRED_LOG_MARKERS = (
    "--no-model-autodiscovery: skipping default-path model discovery and auto-download",
    "--no-community: observer mode.",
    "SIGTERM received",
    "RPC handlers drained, node writers joined, WAL durability barrier completed",
)
OBSERVER_FORBIDDEN_LOG_MARKERS = (
    "Loading model from",
    "Model loaded in ",
    "Community-mode HTTP registration started",
    "Community inference worker started",
    "community mode: model at ",
    "ignoring auto-discovered GGUF",
    "--community: searching ",
    "auto-download:",
)
OBSERVER_TRACKED_LOG_MARKERS = tuple(
    dict.fromkeys(OBSERVER_REQUIRED_LOG_MARKERS + OBSERVER_FORBIDDEN_LOG_MARKERS)
)

FORBIDDEN_PEER_PATHS = (
    "/community/register",
    "/community/heartbeat",
    "/community/claim_work",
    "/community/submit_work",
    "/community/region",
    "/community/reward_approve",
    "/shards/announce",
    "/shards/join",
    "/shards/auto_plan",
    "/inference/run",
    "/inference/run_sharded",
    "/inference/run_community_sharded",
    "/inference/onchain/submit",
    "/tx/submit",
)
FORBIDDEN_PEER_PATH_PREFIXES = ("/community/shards/",)
PERMITTED_PEER_METHODS = frozenset({"GET", "HEAD"})

MAX_TRACE_BYTES = 16 * 1024 * 1024
MAX_TRACE_LINES = 200_000
MAX_TRACE_LINE_BYTES = 16384
MAX_TRACE_DRAIN_BYTES_PER_CALL = 262144
MAX_EVIDENCE_FILE_BYTES = 262144
MAX_TOTAL_EVIDENCE_BYTES = 1024 * 1024
MAX_PEER_REQUEST_BODY_BYTES = 65536
MAX_CAPTURED_PEER_REQUESTS = 200
DEFAULT_PEER_REQUEST_TIMEOUT_SECS = 5.0
DEFAULT_READY_TIMEOUT_SECS = 30.0
DEFAULT_OBSERVATION_SECS = 7.0
DEFAULT_SIGTERM_TIMEOUT_SECS = 30.0
DEFAULT_POST_EXIT_SETTLE_SECS = 1.5
DEFAULT_DESCENDANT_DRAIN_SECS = 2.0
DEFAULT_KILL_WAIT_SECS = 5.0
STRACE_STRING_LIMIT = 4096

FORBIDDEN_EVIDENCE_SUFFIXES = frozenset(
    {".gguf", ".arc-int8", ".strace", ".trace", ".fifo", ".key", ".pem"}
)
RAW_TRACE_LINE_MARKERS = (
    b"openat(",
    b"openat2(",
    b"newfstatat(",
    b"statx(",
    b"+++ exited with ",
    b"+++ killed by ",
    b"<unfinished ...>",
)

HEX40_RE = re.compile(r"^[0-9a-f]{40}$")
PID_PREFIX_RE = re.compile(r"^\[pid\s+(\d+)\]\s+(.*)$")
FILE_PID_PREFIX_RE = re.compile(r"^([1-9][0-9]*)[ \t]+(.*)$")
EXECVE_RE = re.compile(r'^execve\("((?:[^"\\]|\\.)*)"')
EXECVEAT_RE = re.compile(r'^execveat\([^,]+,\s*"((?:[^"\\]|\\.)*)"')
COMPLETE_SYSCALL_RE = re.compile(
    r"^([a-zA-Z_][a-zA-Z0-9_]*)\((.*)\)\s+=\s+(?:-?\d+(?:<[^>\n]+>)?|0x[0-9a-fA-F]+|\?)(?:\s+.*)?$"
)
UNFINISHED_SYSCALL_RE = re.compile(
    r"^([a-zA-Z_][a-zA-Z0-9_]*)\((.*)\s*<unfinished \.\.\.>$"
)
RESUMED_SYSCALL_RE = re.compile(r"^<\.\.\.\s+([a-zA-Z_][a-zA-Z0-9_]*)\s+resumed>(.*)$")
RESUMED_COMPLETE_RE = re.compile(
    r"^(.*)\)\s+=\s+(?:-?\d+(?:<[^>\n]+>)?|0x[0-9a-fA-F]+|\?)(?:\s+.*)?$"
)
QUOTED_STR_RE = re.compile(r'"((?:[^"\\]|\\.)*)"')
TRUNCATED_STR_RE = re.compile(r'"\.\.\.')
DECODED_FD_PATH_RE = re.compile(r"(?<![A-Za-z0-9_])\d+<([^>\n]+)>")
EXITED_RE = re.compile(r"^\+\+\+\s+exited with (\d+)\s+\+\+\+$")
KILLED_RE = re.compile(r"^\+\+\+\s+killed by ([A-Za-z0-9_+]+)(?:\s+\(core dumped\))?\s+\+\+\+$")
SIGNAL_LINE_RE = re.compile(r"^---\s+([A-Z][A-Z0-9_+]+)\s+\{.+\}\s+---$")
STOPPED_SIGNAL_RE = re.compile(r"^---\s+stopped by\s+([A-Z][A-Z0-9_+]+)\s+---$")
STRACE_ATTACHED_RE = re.compile(r"^strace:\s+Process\s+(\d+)\s+attached$")
STRACE_DETACHED_RE = re.compile(r"^strace:\s+Process\s+\d+\s+detached$")

CLEANUP_FAILURES = worker_qual.CLEANUP_FAILURES
RUNTIME_ERRORS = (
    worker_qual.QualificationError,
    OSError,
    ValueError,
    RuntimeError,
    subprocess.SubprocessError,
    http.client.HTTPException,
    json.JSONDecodeError,
    UnicodeDecodeError,
)


@dataclass(frozen=True)
class VerifiedProcess:
    pid: int
    ppid: int
    pgid: int
    starttime: int
    exe_path: str


@dataclass(frozen=True)
class TeardownResult:
    exit_code: int
    forced_kill: bool
    signaled_cleanly: bool
    reaped: bool
    surviving_descendants: tuple[int, ...]
    teardown_errors: tuple[str, ...] = ()


@dataclass(frozen=True)
class StagedModelFixture:
    staged_path: Path
    source_path: Path
    materialization: str
    bytes_size: int
    sha256: str
    expected_blake3: str
    source_dev: int
    source_ino: int
    staged_dev: int
    staged_ino: int
    staged_mtime_ns: int
    staged_ctime_ns: int

    def to_redacted_dict(self) -> dict[str, Any]:
        return {
            "staged_location": "<isolated_home>/.arc-models/llama2-7b.gguf",
            "materialization": self.materialization,
            "bytes": self.bytes_size,
            "sha256": self.sha256,
            "expected_blake3": self.expected_blake3,
            "inode_matches_source": (
                self.staged_dev == self.source_dev and self.staged_ino == self.source_ino
            ),
        }


def validate_candidate_commit(commit: str | None) -> str:
    if not isinstance(commit, str) or HEX40_RE.fullmatch(commit) is None:
        raise worker_qual.QualificationError(
            f"--candidate-commit must be a 40-character lowercase hex SHA, got {commit!r}"
        )
    return commit


def validate_expected_version(expected_version: str | None, pins: worker_qual.RepoPins) -> str:
    if expected_version is None:
        return pins.candidate_version
    if not isinstance(expected_version, str) or worker_qual.SEMVER_RE.fullmatch(expected_version) is None:
        raise worker_qual.QualificationError(
            f"--expected-version must be a valid semver string, got {expected_version!r}"
        )
    if expected_version != pins.candidate_version:
        raise worker_qual.QualificationError(
            f"--expected-version {expected_version!r} does not match Cargo.toml version {pins.candidate_version!r}"
        )
    return expected_version


def validate_observer_source_literals(repo_root: Path) -> None:
    node_main_rs = repo_root / "crates" / "arc-node" / "src" / "main.rs"
    worker_qual.ensure_regular_non_symlink(node_main_rs, "crates/arc-node/src/main.rs")
    text = node_main_rs.read_text(encoding="utf-8")
    for literal in OBSERVER_REQUIRED_LOG_MARKERS:
        if literal not in text:
            raise worker_qual.QualificationError(
                f"crates/arc-node/src/main.rs missing bound observer log literal: {literal!r}"
            )


def require_linux_supervision_primitives() -> None:
    missing: list[str] = []
    for mod, name in (
        (os, "pidfd_open"),
        (signal, "pidfd_send_signal"),
        (os, "waitid"),
        (os, "P_PID"),
        (os, "WEXITED"),
        (os, "WNOHANG"),
        (os, "WNOWAIT"),
        (os, "CLD_EXITED"),
        (os, "CLD_KILLED"),
        (os, "CLD_DUMPED"),
    ):
        if not hasattr(mod, name):
            missing.append(name)
    if missing:
        raise worker_qual.QualificationError(
            f"strict Linux pidfd/waitid supervision primitives unavailable: {', '.join(missing)}"
        )
    try:
        probe_fd = os.pidfd_open(os.getpid(), 0)
    except OSError as error:
        raise worker_qual.QualificationError(
            f"Linux pidfd_open kernel support unavailable: {error}"
        ) from error
    try:
        fdinfo_pid = read_pidfd_target_pid(probe_fd)
        if fdinfo_pid != os.getpid():
            raise worker_qual.QualificationError(
                f"/proc/self/fdinfo pidfd verification unavailable (expected {os.getpid()}, got {fdinfo_pid!r})"
            )
        signal.pidfd_send_signal(probe_fd, 0)
    except OSError as error:
        raise worker_qual.QualificationError(
            f"Linux pidfd_send_signal kernel support unavailable: {error}"
        ) from error
    finally:
        try:
            os.close(probe_fd)
        except OSError:
            pass


def ensure_disjoint_directories(
    output_dir: Path,
    private_dir: Path,
    model_source_dir: Path,
) -> None:
    resolved_output = output_dir.resolve()
    resolved_private = private_dir.resolve()
    resolved_model_dir = model_source_dir.resolve()
    pairs = (
        ("output_dir", resolved_output, "private_dir", resolved_private),
        ("output_dir", resolved_output, "model_dir", resolved_model_dir),
        ("private_dir", resolved_private, "model_dir", resolved_model_dir),
    )
    for left_name, left_path, right_name, right_path in pairs:
        if (
            left_path == right_path
            or left_path in right_path.parents
            or right_path in left_path.parents
        ):
            raise worker_qual.QualificationError(
                f"{left_name} and {right_name} must be strictly disjoint directories"
            )


def stage_verified_default_model(
    source_model_path: Path,
    isolated_home: Path,
    pins: worker_qual.RepoPins,
) -> StagedModelFixture:
    source_info = worker_qual.ensure_regular_non_symlink(source_model_path, "pinned source GGUF model")
    verified_source = worker_qual.verify_model_artifact(source_model_path, pins)
    resolved_source = source_model_path.resolve()

    if isolated_home.is_symlink() or not isolated_home.is_dir():
        raise worker_qual.QualificationError("isolated_home must be a regular directory")
    models_dir = isolated_home / ".arc-models"
    if models_dir.is_symlink():
        raise worker_qual.QualificationError("isolated .arc-models directory must not be a symlink")
    models_dir.mkdir(mode=0o700, exist_ok=True)
    os.chmod(models_dir, 0o700)

    staged_path = models_dir / "llama2-7b.gguf"
    if staged_path.exists() or staged_path.is_symlink():
        raise worker_qual.QualificationError(
            "refusing to reuse existing staged default-path model file"
        )

    materialization = "hardlink"
    try:
        os.link(resolved_source, staged_path)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise worker_qual.QualificationError(
                f"failed to hardlink verified pinned model into isolated default path: {error}"
            ) from error
        materialization = "copy"
        shutil.copyfile(resolved_source, staged_path)

    staged_info = worker_qual.ensure_regular_non_symlink(
        staged_path,
        "staged isolated default-path GGUF model",
    )
    if staged_info.st_size != pins.model_size:
        raise worker_qual.QualificationError(
            f"staged model byte size mismatch: expected {pins.model_size}, found {staged_info.st_size}"
        )
    if materialization == "hardlink":
        if (staged_info.st_dev, staged_info.st_ino) != (source_info.st_dev, source_info.st_ino):
            raise worker_qual.QualificationError(
                "hardlinked staged model inode does not match verified source model"
            )
        staged_sha256 = verified_source["sha256"]
    else:
        staged_sha256 = worker_qual.sha256_file(staged_path)
        if staged_sha256 != pins.model_sha256:
            raise worker_qual.QualificationError(
                f"copied staged model sha256 mismatch: expected {pins.model_sha256}, found {staged_sha256}"
            )

    return StagedModelFixture(
        staged_path=staged_path,
        source_path=resolved_source,
        materialization=materialization,
        bytes_size=staged_info.st_size,
        sha256=staged_sha256,
        expected_blake3=pins.model_blake3,
        source_dev=source_info.st_dev,
        source_ino=source_info.st_ino,
        staged_dev=staged_info.st_dev,
        staged_ino=staged_info.st_ino,
        staged_mtime_ns=staged_info.st_mtime_ns,
        staged_ctime_ns=staged_info.st_ctime_ns,
    )


def verify_staged_model_intact(fixture: StagedModelFixture, pins: worker_qual.RepoPins) -> None:
    info = worker_qual.ensure_regular_non_symlink(
        fixture.staged_path,
        "post-run staged default-path GGUF model",
    )
    if info.st_size != pins.model_size:
        raise worker_qual.QualificationError(
            f"staged model byte size changed after observer run: expected {pins.model_size}, found {info.st_size}"
        )
    if (info.st_dev, info.st_ino) != (fixture.staged_dev, fixture.staged_ino):
        raise worker_qual.QualificationError(
            "staged default-path model inode changed during observer run"
        )
    if info.st_mtime_ns != fixture.staged_mtime_ns or info.st_ctime_ns != fixture.staged_ctime_ns:
        raise worker_qual.QualificationError(
            "staged default-path model timestamps changed during observer run"
        )
    if fixture.materialization == "hardlink":
        source_info = worker_qual.ensure_regular_non_symlink(
            fixture.source_path,
            "post-run pinned source GGUF model",
        )
        if source_info.st_size != pins.model_size:
            raise worker_qual.QualificationError(
                f"pinned source model byte size changed after observer run: expected {pins.model_size}, found {source_info.st_size}"
            )
        if (source_info.st_dev, source_info.st_ino) != (fixture.source_dev, fixture.source_ino):
            raise worker_qual.QualificationError(
                "pinned source model inode changed during observer run"
            )
    actual_sha = worker_qual.sha256_file(fixture.staged_path)
    if actual_sha != pins.model_sha256:
        raise worker_qual.QualificationError(
            f"staged default-path model sha256 changed during observer run ({fixture.materialization})"
        )


def resolve_strace_binary(strace_binary: Path | None = None) -> tuple[Path, str]:
    if strace_binary is not None:
        candidate = strace_binary
    else:
        located = shutil.which("strace")
        if not located:
            raise worker_qual.QualificationError(
                "Linux strace binary is required for observer model-access tracing and was not found in PATH"
            )
        candidate = Path(located)
    resolved = candidate.resolve()
    worker_qual.verify_binary_artifact(resolved, "strace binary")
    completed = subprocess.run(
        [str(resolved), "-V"],
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if completed.returncode != 0:
        raise worker_qual.QualificationError(
            f"strace -V failed with exit code {completed.returncode}"
        )
    first_line = (completed.stdout.splitlines() or ["unknown"])[0].strip()[:120]
    return resolved, first_line


def build_observer_command(
    node_binary: Path,
    rpc_port: int,
    data_dir: Path,
    genesis_path: Path,
    keyfile_path: Path,
    peer_url: str,
) -> list[str]:
    parsed = urlparse(peer_url)
    if parsed.scheme != "http" or parsed.hostname != "127.0.0.1" or not parsed.port:
        raise worker_qual.QualificationError(
            f"loopback peer URL must be literal http://127.0.0.1:<port>, got {peer_url!r}"
        )
    cmd = [
        str(node_binary.resolve()),
        "--rpc",
        f"127.0.0.1:{rpc_port}",
        "--p2p-port",
        "0",
        "--stake",
        "0",
        "--min-stake",
        "0",
        "--data-dir",
        str(data_dir),
        "--genesis",
        str(genesis_path),
        "--validator-key-file",
        str(keyfile_path),
        "--no-community",
        "--no-model-autodiscovery",
        "--community-rpc-url",
        peer_url,
    ]
    for forbidden in FORBIDDEN_OBSERVER_CLI_FLAGS:
        if forbidden in cmd:
            raise worker_qual.QualificationError(
                f"observer command must not contain forbidden worker/model flag {forbidden!r}"
            )
    return cmd


def build_strace_command(
    strace_binary: Path,
    trace_output_path: Path,
    observer_cmd: list[str],
) -> list[str]:
    cmd = [
        str(strace_binary),
        "-f",
        "-y",
        "-s",
        str(STRACE_STRING_LIMIT),
        "-e",
        "trace=%file",
        "-o",
        str(trace_output_path),
        "--",
        *observer_cmd,
    ]
    flags = cmd[: cmd.index("--")]
    if "-D" in flags or "--daemonize" in flags or "-qq" in flags:
        raise worker_qual.QualificationError("strace daemonize (-D) or quiet-exit (-qq) mode is forbidden")
    return cmd


def read_pidfd_target_pid(pidfd: int, proc_root: Path = Path("/proc")) -> int | None:
    fdinfo_path = proc_root / "self" / "fdinfo" / str(pidfd)
    try:
        text = fdinfo_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    for line in text.splitlines():
        if line.startswith("Pid:"):
            raw = line.split(":", 1)[1].strip()
            try:
                pid_value = int(raw)
            except ValueError:
                return None
            return pid_value if pid_value > 0 else None
    return None


def read_proc_process_info(
    pid: int,
    proc_root: Path = Path("/proc"),
    *,
    required_ppid: int | None = None,
    required_pgid: int | None = None,
) -> VerifiedProcess | None:
    entry = proc_root / str(pid)
    try:
        stat_text = (entry / "stat").read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    rparen = stat_text.rfind(")")
    if rparen == -1:
        return None
    fields = stat_text[rparen + 2 :].split()
    if len(fields) < 20:
        return None
    if fields[0] in ("Z", "X"):
        return None
    try:
        ppid = int(fields[1])
        pgid = int(fields[2])
        starttime = int(fields[19])
    except ValueError:
        return None
    if required_ppid is not None and ppid != required_ppid:
        return None
    if required_pgid is not None and pgid != required_pgid:
        return None
    exe_link = entry / "exe"
    try:
        exe_path = str(exe_link.resolve(strict=True))
    except FileNotFoundError:
        return None
    return VerifiedProcess(
        pid=pid,
        ppid=ppid,
        pgid=pgid,
        starttime=starttime,
        exe_path=exe_path,
    )


def list_live_pids_in_pgid(pgid: int, proc_root: Path = Path("/proc")) -> list[int]:
    if not proc_root.is_dir():
        raise worker_qual.QualificationError(
            f"Linux /proc filesystem is required for process-group inspection: {proc_root}"
        )
    live: list[int] = []
    for entry in proc_root.iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        try:
            stat_text = (entry / "stat").read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        rparen = stat_text.rfind(")")
        if rparen == -1:
            continue
        fields = stat_text[rparen + 2 :].split()
        if len(fields) < 3 or fields[0] in ("Z", "X"):
            continue
        try:
            entry_pgid = int(fields[2])
        except ValueError:
            continue
        if entry_pgid == pgid:
            live.append(pid)
    return sorted(live)


def discover_verified_traced_child(
    tracer_pid: int,
    owned_pgid: int,
    expected_binary: Path,
    proc_root: Path = Path("/proc"),
) -> VerifiedProcess | None:
    if not proc_root.is_dir():
        raise worker_qual.QualificationError(
            f"Linux /proc filesystem is required for exact descendant verification: {proc_root}"
        )
    expected_exe = str(expected_binary.resolve())
    matches: list[VerifiedProcess] = []
    for entry in proc_root.iterdir():
        if not entry.name.isdigit():
            continue
        pid = int(entry.name)
        if pid == tracer_pid:
            continue
        info = read_proc_process_info(
            pid,
            proc_root=proc_root,
            required_ppid=tracer_pid,
            required_pgid=owned_pgid,
        )
        if info is None:
            continue
        if info.pgid != owned_pgid or info.ppid != tracer_pid:
            continue
        if info.exe_path != expected_exe:
            continue
        matches.append(info)
    if len(matches) > 1:
        raise worker_qual.QualificationError(
            f"ambiguous traced native descendant count ({len(matches)}) in owned pgid={owned_pgid}"
        )
    return matches[0] if matches else None


def validate_pidfd_child_identity(
    pidfd: int,
    expected_child: VerifiedProcess,
    tracer_pid: int,
    owned_pgid: int,
    expected_binary: Path,
    proc_root: Path = Path("/proc"),
) -> VerifiedProcess:
    before_pid = read_pidfd_target_pid(pidfd, proc_root=proc_root)
    if before_pid != expected_child.pid:
        raise worker_qual.QualificationError(
            f"pidfd no longer binds expected native child pid={expected_child.pid} (fdinfo={before_pid!r})"
        )
    current = read_proc_process_info(expected_child.pid, proc_root=proc_root)
    if current is None:
        raise worker_qual.QualificationError(
            f"verified native descendant pid={expected_child.pid} is no longer live"
        )
    expected_exe = str(expected_binary.resolve())
    if (
        current.ppid != tracer_pid
        or current.pgid != owned_pgid
        or current.starttime != expected_child.starttime
        or current.exe_path != expected_exe
    ):
        raise worker_qual.QualificationError(
            f"native descendant identity drifted for pid={expected_child.pid}"
        )
    after_pid = read_pidfd_target_pid(pidfd, proc_root=proc_root)
    if after_pid != expected_child.pid:
        raise worker_qual.QualificationError(
            f"pidfd target changed during identity validation for pid={expected_child.pid} (fdinfo={after_pid!r})"
        )
    return current


def inspect_proc_fds_and_maps_for_models(
    pid_label: str,
    proc_entry: Path,
    isolated_home: Path,
    staged_model_path: Path,
    source_model_path: Path,
    model_file_name: str,
    observer_cwd: Path,
) -> dict[str, int]:
    fd_dir = proc_entry / "fd"
    if not fd_dir.is_dir():
        raise worker_qual.QualificationError(
            f"cannot inspect open file descriptors for {pid_label}: missing {fd_dir.name}"
        )
    open_fd_count = 0
    for entry in sorted(fd_dir.iterdir()):
        if not entry.name.isdigit():
            continue
        open_fd_count += 1
        try:
            target = os.readlink(entry)
        except FileNotFoundError:
            continue
        except OSError as error:
            if error.errno == errno.ENOENT:
                continue
            raise worker_qual.QualificationError(
                f"cannot inspect open descriptor fd={entry.name} for {pid_label}: {error}"
            ) from error
        classified = classify_traced_path(
            candidate_path=target,
            isolated_home=isolated_home,
            staged_model_path=staged_model_path,
            source_model_path=source_model_path,
            model_file_name=model_file_name,
            observer_cwd=observer_cwd,
        )
        if classified is not None:
            category, redacted_label = classified
            raise worker_qual.QualificationError(
                f"{pid_label} holds forbidden open model descriptor: category={category} target={redacted_label}"
            )

    mapped_paths_checked = 0
    maps_path = proc_entry / "maps"
    try:
        maps_text = maps_path.read_text(encoding="utf-8", errors="replace")
    except OSError as error:
        raise worker_qual.QualificationError(
            f"cannot read memory maps for {pid_label}: {error}"
        ) from error
    for line in maps_text.splitlines():
        parts = line.split(None, 5)
        if len(parts) < 6:
            continue
        mapped = parts[5].strip()
        if not mapped or mapped.startswith("["):
            continue
        if mapped.endswith(" (deleted)"):
            mapped = mapped[: -len(" (deleted)")]
        mapped_paths_checked += 1
        classified = classify_traced_path(
            candidate_path=mapped,
            isolated_home=isolated_home,
            staged_model_path=staged_model_path,
            source_model_path=source_model_path,
            model_file_name=model_file_name,
            observer_cwd=observer_cwd,
        )
        if classified is not None:
            category, redacted_label = classified
            raise worker_qual.QualificationError(
                f"{pid_label} holds forbidden mapped model file: category={category} target={redacted_label}"
            )
    if mapped_paths_checked <= 0:
        raise worker_qual.QualificationError(
            f"memory maps for {pid_label} contained zero file-backed mappings; refusing empty maps audit"
        )

    return {
        "open_fd_count": open_fd_count,
        "model_fd_count": 0,
        "mapped_paths_checked": mapped_paths_checked,
        "mapped_model_count": 0,
    }


def decode_waitid_exit_code(info: Any) -> int:
    cld_exited = getattr(os, "CLD_EXITED", 1)
    cld_killed = getattr(os, "CLD_KILLED", 2)
    cld_dumped = getattr(os, "CLD_DUMPED", 3)
    if info.si_code == cld_exited:
        return int(info.si_status)
    if info.si_code in (cld_killed, cld_dumped):
        return -int(info.si_status)
    return -1


class OwnedTracedObserver:
    def __init__(
        self,
        proc: subprocess.Popen[Any],
        expected_tracer_binary: Path,
        expected_child_binary: Path,
        proc_root: Path = Path("/proc"),
        pidfd_open_fn: Callable[[int, int], int] | None = None,
        pidfd_send_signal_fn: Callable[[int, int], None] | None = None,
        close_fd_fn: Callable[[int], None] = os.close,
        waitid_fn: Callable[[int, int, int], Any] | None = None,
        killpg_fn: Callable[[int, int], None] = os.killpg,
        list_pgid_pids_fn: Callable[[int, Path], list[int]] | None = None,
    ) -> None:
        self._proc = proc
        self._leader_pid = int(proc.pid)
        self._owned_pgid = int(proc.pid)
        self._expected_tracer_binary = expected_tracer_binary
        self._expected_child_binary = expected_child_binary
        self._proc_root = proc_root
        self._pidfd_open_fn = pidfd_open_fn or os.pidfd_open
        self._pidfd_send_signal_fn = pidfd_send_signal_fn or (
            lambda fd, sig: signal.pidfd_send_signal(fd, sig)
        )
        self._close_fd_fn = close_fd_fn
        self._waitid_fn = waitid_fn or os.waitid
        self._killpg_fn = killpg_fn
        self._list_pgid_pids_fn = list_pgid_pids_fn or list_live_pids_in_pgid

        self._lock = threading.Lock()
        self._overflow_disarmed = False
        self._overflow_aborted = False
        self._tearing_down = False
        self._reaped = False
        self._leader_exit_code: int | None = None
        self._verified_child: VerifiedProcess | None = None
        self._child_pidfd: int | None = None
        self._teardown_result: TeardownResult | None = None

    @property
    def leader_pid(self) -> int:
        return self._leader_pid

    @property
    def owned_pgid(self) -> int:
        return self._owned_pgid

    @property
    def verified_child(self) -> VerifiedProcess | None:
        with self._lock:
            return self._verified_child

    @property
    def reaped(self) -> bool:
        with self._lock:
            return self._reaped

    def _close_child_pidfd_locked(self) -> None:
        fd = self._child_pidfd
        self._child_pidfd = None
        if fd is not None:
            try:
                self._close_fd_fn(fd)
            except OSError:
                pass

    def poll_leader_nondestructive(self) -> int | None:
        with self._lock:
            if self._reaped or self._leader_exit_code is not None:
                return self._leader_exit_code
            p_pid = getattr(os, "P_PID", 1)
            flags = (
                getattr(os, "WEXITED", 4)
                | getattr(os, "WNOHANG", 1)
                | getattr(os, "WNOWAIT", 0x01000000)
            )
            info = self._waitid_fn(p_pid, self._leader_pid, flags)
            if info is None:
                return None
            self._leader_exit_code = decode_waitid_exit_code(info)
            return self._leader_exit_code

    def verify_tracer_identity(self) -> None:
        with self._lock:
            if self._reaped:
                raise worker_qual.QualificationError("cannot verify tracer identity after reap")
        info = read_proc_process_info(self._leader_pid, proc_root=self._proc_root)
        if info is None:
            raise worker_qual.QualificationError(
                f"tracer leader pid={self._leader_pid} is not live during identity check"
            )
        expected_exe = str(self._expected_tracer_binary.resolve())
        if info.pgid != self._owned_pgid or info.exe_path != expected_exe:
            raise worker_qual.QualificationError(
                f"tracer leader identity mismatch for pid={self._leader_pid}"
            )

    def acquire_and_verify_child(self) -> VerifiedProcess | None:
        with self._lock:
            if self._reaped or self._tearing_down:
                return None
            if self._verified_child is not None and self._child_pidfd is not None:
                return self._verified_child

        candidate = discover_verified_traced_child(
            tracer_pid=self._leader_pid,
            owned_pgid=self._owned_pgid,
            expected_binary=self._expected_child_binary,
            proc_root=self._proc_root,
        )
        if candidate is None:
            return None

        try:
            pidfd = self._pidfd_open_fn(candidate.pid, 0)
        except OSError as error:
            raise worker_qual.QualificationError(
                f"failed to acquire pidfd for verified native child pid={candidate.pid}: {error}"
            ) from error

        stored = False
        try:
            validated = validate_pidfd_child_identity(
                pidfd=pidfd,
                expected_child=candidate,
                tracer_pid=self._leader_pid,
                owned_pgid=self._owned_pgid,
                expected_binary=self._expected_child_binary,
                proc_root=self._proc_root,
            )
            with self._lock:
                if self._reaped or self._tearing_down:
                    return None
                self._close_child_pidfd_locked()
                self._verified_child = validated
                self._child_pidfd = pidfd
                stored = True
                return validated
        finally:
            if not stored:
                try:
                    self._close_fd_fn(pidfd)
                except OSError:
                    pass

    def audit_child_fds_and_maps(
        self,
        isolated_home: Path,
        staged_model_path: Path,
        source_model_path: Path,
        model_file_name: str,
        observer_cwd: Path,
    ) -> dict[str, int]:
        with self._lock:
            if self._reaped or self._child_pidfd is None or self._verified_child is None:
                raise worker_qual.QualificationError(
                    "cannot audit child descriptors without active verified pidfd"
                )
            pidfd = self._child_pidfd
            child = self._verified_child
        validate_pidfd_child_identity(
            pidfd=pidfd,
            expected_child=child,
            tracer_pid=self._leader_pid,
            owned_pgid=self._owned_pgid,
            expected_binary=self._expected_child_binary,
            proc_root=self._proc_root,
        )
        report = inspect_proc_fds_and_maps_for_models(
            pid_label="verified observer child",
            proc_entry=self._proc_root / str(child.pid),
            isolated_home=isolated_home,
            staged_model_path=staged_model_path,
            source_model_path=source_model_path,
            model_file_name=model_file_name,
            observer_cwd=observer_cwd,
        )
        validate_pidfd_child_identity(
            pidfd=pidfd,
            expected_child=child,
            tracer_pid=self._leader_pid,
            owned_pgid=self._owned_pgid,
            expected_binary=self._expected_child_binary,
            proc_root=self._proc_root,
        )
        return report

    def disarm_overflow_callbacks(self) -> None:
        with self._lock:
            self._overflow_disarmed = True

    def request_overflow_abort(self) -> bool:
        with self._lock:
            if self._overflow_disarmed or self._reaped:
                return False
            self._overflow_aborted = True
            try:
                self._killpg_fn(self._owned_pgid, signal.SIGTERM)
            except OSError as error:
                if error.errno != errno.ESRCH:
                    return False
            return True

    def _safe_killpg(self, sig: int, teardown_errors: list[str]) -> None:
        try:
            self._killpg_fn(self._owned_pgid, sig)
        except OSError as error:
            if error.errno != errno.ESRCH:
                teardown_errors.append(f"killpg(sig={sig}) failed: {error}")

    def _safe_poll_leader(self, teardown_errors: list[str]) -> int | None:
        try:
            return self.poll_leader_nondestructive()
        except OSError as error:
            teardown_errors.append(f"waitid(WNOWAIT) failed: {error}")
            return None

    def _safe_list_descendants(self, teardown_errors: list[str]) -> list[int]:
        try:
            return self._list_live_non_leader_descendants()
        except (OSError, worker_qual.QualificationError) as error:
            teardown_errors.append(f"descendant inspection failed: {error}")
            return []

    def _wait_leader_nondestructive(
        self,
        timeout_secs: float,
        teardown_errors: list[str],
    ) -> int | None:
        deadline = time.monotonic() + max(0.0, timeout_secs)
        while True:
            rc = self._safe_poll_leader(teardown_errors)
            if rc is not None:
                return rc
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None
            time.sleep(min(0.025, remaining))

    def _list_live_non_leader_descendants(self) -> list[int]:
        return [
            pid
            for pid in self._list_pgid_pids_fn(self._owned_pgid, self._proc_root)
            if pid != self._leader_pid
        ]

    def _wait_descendants_until(self, deadline: float, teardown_errors: list[str]) -> list[int]:
        descendants = self._safe_list_descendants(teardown_errors)
        while descendants and time.monotonic() < deadline:
            time.sleep(min(0.025, max(0.0, deadline - time.monotonic())))
            descendants = self._safe_list_descendants(teardown_errors)
        return descendants

    def shutdown_and_reap(
        self,
        grace_secs: float,
        descendant_drain_secs: float = DEFAULT_DESCENDANT_DRAIN_SECS,
        kill_wait_secs: float = DEFAULT_KILL_WAIT_SECS,
    ) -> TeardownResult:
        with self._lock:
            if self._teardown_result is not None:
                return self._teardown_result
            self._overflow_disarmed = True
            self._tearing_down = True
            child = self._verified_child
            pidfd = self._child_pidfd

        forced_kill = False
        signaled_cleanly = False
        teardown_errors: list[str] = []
        deferred_interrupt: worker_qual.QualificationInterrupted | None = None
        leader_rc: int | None = None
        live_descendants: list[int] = []
        reaped = False
        final_exit_code = -1

        try:
            try:
                leader_rc = self._safe_poll_leader(teardown_errors)
                if leader_rc is None:
                    if child is not None and pidfd is not None:
                        try:
                            validate_pidfd_child_identity(
                                pidfd=pidfd,
                                expected_child=child,
                                tracer_pid=self._leader_pid,
                                owned_pgid=self._owned_pgid,
                                expected_binary=self._expected_child_binary,
                                proc_root=self._proc_root,
                            )
                            self._pidfd_send_signal_fn(pidfd, signal.SIGTERM)
                            signaled_cleanly = True
                        except (worker_qual.QualificationError, ProcessLookupError, OSError):
                            signaled_cleanly = False
                    if signaled_cleanly:
                        leader_rc = self._wait_leader_nondestructive(grace_secs, teardown_errors)
                        if leader_rc is None:
                            forced_kill = True
                    else:
                        forced_kill = True
            except worker_qual.QualificationInterrupted as interrupted:
                deferred_interrupt = interrupted
                forced_kill = True

            if leader_rc is None:
                forced_kill = True
                try:
                    self._safe_killpg(signal.SIGKILL, teardown_errors)
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                    self._safe_killpg(signal.SIGKILL, teardown_errors)
                kill_deadline = time.monotonic() + max(0.0, kill_wait_secs)
                try:
                    leader_rc = self._wait_leader_nondestructive(kill_wait_secs, teardown_errors)
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                    leader_rc = self._wait_leader_nondestructive(
                        max(0.0, kill_deadline - time.monotonic()), teardown_errors
                    )

            try:
                drain_deadline = time.monotonic() + max(0.0, descendant_drain_secs)
                live_descendants = self._wait_descendants_until(drain_deadline, teardown_errors)
            except worker_qual.QualificationInterrupted as interrupted:
                if deferred_interrupt is None:
                    deferred_interrupt = interrupted
                forced_kill = True
                live_descendants = self._safe_list_descendants(teardown_errors)

            if live_descendants or teardown_errors:
                forced_kill = True
                try:
                    self._safe_killpg(signal.SIGKILL, teardown_errors)
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                    self._safe_killpg(signal.SIGKILL, teardown_errors)
                kill_deadline = time.monotonic() + max(0.0, kill_wait_secs)
                try:
                    live_descendants = self._wait_descendants_until(kill_deadline, teardown_errors)
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                    live_descendants = self._wait_descendants_until(kill_deadline, teardown_errors)
        finally:
            with self._lock:
                self._close_child_pidfd_locked()
            if leader_rc is None:
                try:
                    leader_rc = self._safe_poll_leader(teardown_errors)
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                    leader_rc = self._safe_poll_leader(teardown_errors)
            if leader_rc is not None:
                for reap_attempt in range(2):
                    try:
                        reaped_rc = self._proc.wait(timeout=1.0)
                        final_exit_code = int(reaped_rc)
                        reaped = True
                        break
                    except worker_qual.QualificationInterrupted as interrupted:
                        if deferred_interrupt is None:
                            deferred_interrupt = interrupted
                        if reap_attempt == 1:
                            forced_kill = True
                            teardown_errors.append("leader reap wait interrupted")
                            final_exit_code = int(leader_rc)
                            reaped = False
                    except (subprocess.TimeoutExpired, OSError) as error:
                        forced_kill = True
                        teardown_errors.append(f"leader reap wait failed: {error}")
                        final_exit_code = int(leader_rc)
                        reaped = False
                        break
            else:
                forced_kill = True

            result = TeardownResult(
                exit_code=final_exit_code,
                forced_kill=forced_kill,
                signaled_cleanly=signaled_cleanly,
                reaped=reaped,
                surviving_descendants=tuple(live_descendants),
                teardown_errors=tuple(teardown_errors),
            )
            with self._lock:
                if reaped:
                    self._reaped = True
                    self._teardown_result = result

        if deferred_interrupt is not None:
            raise deferred_interrupt
        return result


def unescape_strace_string(raw: str) -> str:
    return raw.replace('\\"', '"').replace("\\\\", "\\")


def classify_traced_path(
    candidate_path: str,
    isolated_home: Path,
    staged_model_path: Path,
    source_model_path: Path,
    model_file_name: str,
    observer_cwd: Path,
) -> tuple[str, str] | None:
    cleaned = candidate_path.strip()
    if cleaned.endswith(" (deleted)"):
        cleaned = cleaned[: -len(" (deleted)")]
    if not cleaned:
        return None
    norm = os.path.normpath(cleaned)
    lowered = norm.lower()
    base_name = os.path.basename(norm)
    lowered_base = base_name.lower()

    staged_norm = os.path.normpath(str(staged_model_path))
    staged_resolved = (
        os.path.normpath(str(staged_model_path.resolve()))
        if staged_model_path.exists()
        else staged_norm
    )
    arc_models_dir_norm = os.path.normpath(str(isolated_home / ".arc-models"))
    source_norm = os.path.normpath(str(source_model_path))
    source_dir_norm = os.path.normpath(str(source_model_path.parent))

    if norm in (staged_norm, staged_resolved):
        return "default_model_file", "<isolated_home>/.arc-models/llama2-7b.gguf"

    if norm == arc_models_dir_norm or norm.startswith(arc_models_dir_norm + "/"):
        rel = os.path.relpath(norm, arc_models_dir_norm)
        label = "<isolated_home>/.arc-models" if rel == "." else f"<isolated_home>/.arc-models/{rel}"
        return "arc_models_dir", label

    if norm == source_norm or norm == source_dir_norm or norm.startswith(source_dir_norm + "/"):
        return "source_model_artifact", "<source_model_dir>"

    cwd_candidates = {
        os.path.normpath(str(observer_cwd / "llama2-7b.gguf")),
        os.path.normpath(str(observer_cwd / "llama-2-7b.Q4_K_M.gguf")),
    }
    static_candidates = {
        os.path.normpath(item) for item in DEFAULT_DISCOVERY_CANDIDATES
    } | cwd_candidates
    if norm in static_candidates or cleaned in DEFAULT_DISCOVERY_CANDIDATES:
        return "default_discovery_candidate", base_name

    if lowered_base in (
        "llama2-7b.gguf",
        "llama-2-7b.q4_k_m.gguf",
        model_file_name.lower(),
    ):
        return "default_discovery_candidate", base_name

    if lowered.endswith("/.arc-models") or "/.arc-models/" in lowered or lowered == ".arc-models":
        return "arc_models_dir", "<arc_models_dir>"

    for suffix in MODEL_SUFFIXES:
        if lowered_base.endswith(suffix):
            return "gguf_or_int8_extension", f"<model_file>{suffix}"

    return None


class ObserverTraceAnalyzer:
    def __init__(
        self,
        expected_node_binary: Path,
        isolated_home: Path,
        staged_model_path: Path,
        source_model_path: Path,
        model_file_name: str,
        observer_cwd: Path,
    ) -> None:
        self._expected_exe_norm = os.path.normpath(str(expected_node_binary))
        self._expected_exe_resolved = os.path.normpath(str(expected_node_binary.resolve()))
        self._isolated_home = isolated_home
        self._staged_model_path = staged_model_path
        self._source_model_path = source_model_path
        self._model_file_name = model_file_name
        self._observer_cwd = observer_cwd

        self.total_lines = 0
        self.syscall_lines = 0
        self.signal_lines = 0
        self.malformed_line_count = 0
        self.truncated_line_count = 0
        self.truncated_string_count = 0
        self.unfinished_opened_count = 0
        self.unfinished_resumed_count = 0
        self.unfinished_mismatch_count = 0
        self.ambiguous_unprefixed_event_count = 0
        self._pending_unfinished: dict[int | None, str] = {}
        self.observed_pids: set[int] = set()
        self._live_pids: set[int] = set()
        self.execve_target_matched = False
        self.unexpected_execve_count = 0
        self.unexpected_execve_basenames: list[str] = []
        self.pid_exit_codes: dict[int, int] = {}
        self.unprefixed_exit_codes: list[int] = []
        self.total_unprefixed_exits = 0
        self.killed_signals: list[str] = []
        self.detached_events = 0
        self.strace_error_lines = 0
        self.sigterm_observed = False
        self.model_access_count = 0
        self.model_access_by_category: dict[str, int] = {}
        self.model_access_by_syscall: dict[str, int] = {}
        self.redacted_model_access_samples: list[dict[str, str]] = []

    def record_truncated_line(self) -> None:
        self.truncated_line_count += 1

    def _matches_expected_binary(self, raw_exe: str) -> bool:
        norm = os.path.normpath(raw_exe)
        if norm in (self._expected_exe_norm, self._expected_exe_resolved):
            return True
        if os.path.exists(norm):
            return os.path.normpath(os.path.realpath(norm)) == self._expected_exe_resolved
        return False

    def _inspect_exec_target(self, syscall_name: str, body: str) -> None:
        match = EXECVE_RE.match(body) if syscall_name == "execve" else EXECVEAT_RE.match(body)
        if match is None:
            self.malformed_line_count += 1
            return
        raw_exe = unescape_strace_string(match.group(1))
        if self._matches_expected_binary(raw_exe):
            self.execve_target_matched = True
        else:
            self.unexpected_execve_count += 1
            if len(self.unexpected_execve_basenames) < 16:
                self.unexpected_execve_basenames.append(os.path.basename(raw_exe) or "unknown")

    def _scan_paths_in_text(self, syscall_name: str, text: str) -> None:
        if TRUNCATED_STR_RE.search(text) is not None:
            self.truncated_string_count += 1

        extracted_paths: list[str] = []
        for match in QUOTED_STR_RE.finditer(text):
            extracted_paths.append(unescape_strace_string(match.group(1)))
        for match in DECODED_FD_PATH_RE.finditer(text):
            extracted_paths.append(match.group(1))

        matched_categories_this_line: set[tuple[str, str]] = set()
        for candidate in extracted_paths:
            classified = classify_traced_path(
                candidate_path=candidate,
                isolated_home=self._isolated_home,
                staged_model_path=self._staged_model_path,
                source_model_path=self._source_model_path,
                model_file_name=self._model_file_name,
                observer_cwd=self._observer_cwd,
            )
            if classified is not None:
                matched_categories_this_line.add(classified)

        for category, redacted_label in sorted(matched_categories_this_line):
            self.model_access_count += 1
            self.model_access_by_category[category] = (
                self.model_access_by_category.get(category, 0) + 1
            )
            self.model_access_by_syscall[syscall_name] = (
                self.model_access_by_syscall.get(syscall_name, 0) + 1
            )
            if len(self.redacted_model_access_samples) < 16:
                self.redacted_model_access_samples.append(
                    {
                        "syscall": syscall_name,
                        "category": category,
                        "redacted_target": redacted_label,
                    }
                )

    def ingest_line(self, line: str) -> None:
        stripped = line.strip()
        if not stripped:
            return
        self.total_lines += 1

        attached_match = STRACE_ATTACHED_RE.fullmatch(stripped)
        if attached_match is not None:
            attached_pid = int(attached_match.group(1))
            self.observed_pids.add(attached_pid)
            self._live_pids.add(attached_pid)
            return
        if STRACE_DETACHED_RE.fullmatch(stripped):
            self.detached_events += 1
            return
        if stripped.startswith("strace:"):
            self.strace_error_lines += 1
            return

        pid: int | None = None
        body = stripped
        pid_match = PID_PREFIX_RE.match(stripped) or FILE_PID_PREFIX_RE.match(stripped)
        if pid_match is not None:
            pid = int(pid_match.group(1))
            self.observed_pids.add(pid)
            self._live_pids.add(pid)
            body = pid_match.group(2)

        exit_match = EXITED_RE.fullmatch(body)
        if exit_match is not None:
            code = int(exit_match.group(1))
            if pid is not None:
                self.pid_exit_codes[pid] = code
                self._live_pids.discard(pid)
            else:
                self.total_unprefixed_exits += 1
                if len(self._live_pids) == 1:
                    sole_pid = next(iter(self._live_pids))
                    self.pid_exit_codes[sole_pid] = code
                    self._live_pids.discard(sole_pid)
                elif len(self._live_pids) == 0:
                    self.unprefixed_exit_codes.append(code)
                else:
                    self.ambiguous_unprefixed_event_count += 1
            return

        killed_match = KILLED_RE.fullmatch(body)
        if killed_match is not None:
            self.killed_signals.append(killed_match.group(1))
            if pid is not None:
                self._live_pids.discard(pid)
            elif len(self._live_pids) == 1:
                self._live_pids.clear()
            return

        sig_match = SIGNAL_LINE_RE.fullmatch(body) or STOPPED_SIGNAL_RE.fullmatch(body)
        if sig_match is not None:
            self.signal_lines += 1
            if sig_match.group(1) == "SIGTERM":
                self.sigterm_observed = True
            return

        unfinished_match = UNFINISHED_SYSCALL_RE.fullmatch(body)
        if unfinished_match is not None:
            syscall_name = unfinished_match.group(1)
            self.syscall_lines += 1
            self.unfinished_opened_count += 1
            if pid is not None:
                effective_pid: int | None = pid
            elif len(self._live_pids) == 1:
                effective_pid = next(iter(self._live_pids))
            elif len(self._live_pids) == 0:
                effective_pid = None
            else:
                self.ambiguous_unprefixed_event_count += 1
                self.unfinished_mismatch_count += 1
                return
            if effective_pid in self._pending_unfinished:
                self.unfinished_mismatch_count += 1
            self._pending_unfinished[effective_pid] = syscall_name
            if syscall_name in ("execve", "execveat"):
                self._inspect_exec_target(syscall_name, body)
            self._scan_paths_in_text(syscall_name, body)
            return

        resumed_match = RESUMED_SYSCALL_RE.fullmatch(body)
        if resumed_match is not None:
            syscall_name = resumed_match.group(1)
            rest = resumed_match.group(2)
            if RESUMED_COMPLETE_RE.fullmatch(rest) is None:
                self.malformed_line_count += 1
                return
            self.unfinished_resumed_count += 1
            expected_call: str | None = None
            if pid is not None:
                if pid in self._pending_unfinished:
                    expected_call = self._pending_unfinished.pop(pid)
                elif None in self._pending_unfinished and len(self._pending_unfinished) == 1:
                    expected_call = self._pending_unfinished.pop(None)
            elif len(self._live_pids) >= 2:
                self.ambiguous_unprefixed_event_count += 1
            elif None in self._pending_unfinished:
                expected_call = self._pending_unfinished.pop(None)
            elif len(self._live_pids) == 1:
                sole_pid = next(iter(self._live_pids))
                expected_call = self._pending_unfinished.pop(sole_pid, None)
            if expected_call != syscall_name:
                self.unfinished_mismatch_count += 1
            self._scan_paths_in_text(syscall_name, rest)
            return

        complete_match = COMPLETE_SYSCALL_RE.fullmatch(body)
        if complete_match is not None:
            syscall_name = complete_match.group(1)
            self.syscall_lines += 1
            if syscall_name in ("execve", "execveat"):
                self._inspect_exec_target(syscall_name, body)
            self._scan_paths_in_text(syscall_name, body)
            return

        self.malformed_line_count += 1

    def summarize(
        self,
        total_bytes: int,
        stream_eof: bool,
        overflowed: bool,
        overflow_reason: str | None,
        writer_connected: bool,
        trace_sha256: str,
        read_error: str | None = None,
    ) -> dict[str, Any]:
        nonzero_exit_count = sum(1 for code in self.pid_exit_codes.values() if code != 0) + sum(
            1 for code in self.unprefixed_exit_codes if code != 0
        )
        unclosed_pids = sorted(pid for pid in self.observed_pids if pid not in self.pid_exit_codes)
        return {
            "total_bytes": total_bytes,
            "total_lines": self.total_lines,
            "syscall_lines": self.syscall_lines,
            "signal_lines": self.signal_lines,
            "malformed_line_count": self.malformed_line_count,
            "truncated_line_count": self.truncated_line_count,
            "truncated_string_count": self.truncated_string_count,
            "unfinished_opened_count": self.unfinished_opened_count,
            "unfinished_resumed_count": self.unfinished_resumed_count,
            "pending_unfinished_count": len(self._pending_unfinished),
            "unfinished_mismatch_count": self.unfinished_mismatch_count,
            "ambiguous_unprefixed_event_count": self.ambiguous_unprefixed_event_count,
            "observed_pid_count": len(self.observed_pids),
            "unclosed_pid_count": len(unclosed_pids),
            "stream_eof": stream_eof,
            "writer_connected": writer_connected,
            "overflowed": overflowed,
            "overflow_reason": overflow_reason,
            "read_error": read_error,
            "trace_sha256": trace_sha256,
            "execve_target_matched": self.execve_target_matched,
            "unexpected_execve_count": self.unexpected_execve_count,
            "unexpected_execve_basenames": list(self.unexpected_execve_basenames),
            "exited_thread_count": len(self.pid_exit_codes) + len(self.unprefixed_exit_codes),
            "nonzero_exit_count": nonzero_exit_count,
            "killed_signal_count": len(self.killed_signals),
            "killed_signals": list(self.killed_signals[:8]),
            "detached_events": self.detached_events,
            "strace_error_lines": self.strace_error_lines,
            "sigterm_observed": self.sigterm_observed,
            "model_access_count": self.model_access_count,
            "model_access_by_category": dict(sorted(self.model_access_by_category.items())),
            "model_access_by_syscall": dict(sorted(self.model_access_by_syscall.items())),
            "redacted_model_access_samples": list(self.redacted_model_access_samples),
        }


class BoundedFifoTraceCapture:
    def __init__(
        self,
        fifo_path: Path,
        analyzer: ObserverTraceAnalyzer,
        max_total_bytes: int = MAX_TRACE_BYTES,
        max_total_lines: int = MAX_TRACE_LINES,
        max_line_bytes: int = MAX_TRACE_LINE_BYTES,
        on_overflow: Callable[[], Any] | None = None,
    ) -> None:
        if max_total_bytes <= 0 or max_total_lines <= 0 or max_line_bytes <= 0:
            raise ValueError("trace byte and line bounds must be positive")
        self._fifo_path = fifo_path
        self._analyzer = analyzer
        self._max_total_bytes = max_total_bytes
        self._max_total_lines = max_total_lines
        self._max_line_bytes = max_line_bytes
        self._on_overflow = on_overflow

        self._stop_r, self._stop_w = os.pipe()
        os.set_blocking(self._stop_r, False)
        os.set_blocking(self._stop_w, False)

        self._lock = threading.Lock()
        self._open_done = threading.Event()
        self._done_event = threading.Event()
        self._closed = False
        self._stop_requested = False
        self._writer_connected = False
        self._stream_eof = False
        self._overflowed = False
        self._overflow_reason: str | None = None
        self._read_error: str | None = None
        self._overflow_notified = False
        self._total_bytes = 0
        self._partial_line = bytearray()
        self._sha256 = hashlib.sha256()

        self._thread = threading.Thread(
            target=self._reader_loop,
            name="arc-observer-strace-reader",
            daemon=False,
        )
        self._thread.start()

    def _consume_line_locked(self, raw_line: bytes) -> bool:
        text = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
        self._analyzer.ingest_line(text)
        if self._analyzer.total_lines > self._max_total_lines and not self._overflowed:
            self._overflowed = True
            self._overflow_reason = (
                f"strace output exceeded line limit {self._max_total_lines} "
                f"(observed {self._analyzer.total_lines} lines)"
            )
            return True
        return False

    def _ingest_chunk_locked(self, chunk: bytes) -> bool:
        self._total_bytes += len(chunk)
        self._sha256.update(chunk)
        if self._total_bytes > self._max_total_bytes and not self._overflowed:
            self._overflowed = True
            self._overflow_reason = (
                f"strace output exceeded byte limit {self._max_total_bytes} "
                f"(observed {self._total_bytes} bytes)"
            )
            return True

        pos = 0
        chunk_len = len(chunk)
        while pos < chunk_len:
            newline_idx = chunk.find(b"\n", pos)
            if newline_idx == -1:
                segment = chunk[pos:]
                if len(self._partial_line) + len(segment) > self._max_line_bytes:
                    self._analyzer.record_truncated_line()
                    self._partial_line.clear()
                    if not self._overflowed:
                        self._overflowed = True
                        self._overflow_reason = (
                            f"strace line exceeded max line bound {self._max_line_bytes} bytes; "
                            "refusing truncated trace line"
                        )
                    return True
                self._partial_line.extend(segment)
                break
            part = chunk[pos : newline_idx + 1]
            if len(self._partial_line) + len(part) > self._max_line_bytes:
                self._analyzer.record_truncated_line()
                self._partial_line.clear()
                if not self._overflowed:
                    self._overflowed = True
                    self._overflow_reason = (
                        f"strace line exceeded max line bound {self._max_line_bytes} bytes; "
                        "refusing truncated trace line"
                    )
                return True
            self._partial_line.extend(part)
            if self._consume_line_locked(bytes(self._partial_line)):
                self._partial_line.clear()
                return True
            self._partial_line.clear()
            pos = newline_idx + 1
        return False

    def _flush_partial_locked(self) -> None:
        if self._partial_line and not self._overflowed:
            self._consume_line_locked(bytes(self._partial_line))
        self._partial_line.clear()

    def _drain_fd(self, fifo_fd: int, max_bytes: int = MAX_TRACE_DRAIN_BYTES_PER_CALL) -> bool:
        trigger_overflow = False
        read_total = 0
        with self._lock:
            if self._stream_eof or self._overflowed or self._read_error is not None:
                return False
            while read_total < max_bytes:
                to_read = min(8192, max_bytes - read_total)
                try:
                    chunk = os.read(fifo_fd, to_read)
                except BlockingIOError:
                    break
                except OSError as error:
                    if error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                        break
                    self._read_error = f"strace FIFO read error: {error}"
                    break
                if not chunk:
                    self._stream_eof = True
                    self._flush_partial_locked()
                    break
                read_total += len(chunk)
                if self._ingest_chunk_locked(chunk):
                    if not self._overflow_notified:
                        self._overflow_notified = True
                        trigger_overflow = True
                    break
        if trigger_overflow and self._on_overflow is not None:
            self._on_overflow()
        return trigger_overflow

    def _reader_loop(self) -> None:
        fifo_fd: int | None = None
        try:
            with self._lock:
                if self._stop_requested:
                    return
            try:
                fifo_fd = os.open(self._fifo_path, os.O_RDONLY | os.O_NOFOLLOW)
            except OSError as error:
                with self._lock:
                    if not self._stop_requested:
                        self._read_error = f"strace FIFO open error: {error}"
                return
            finally:
                self._open_done.set()

            with self._lock:
                if self._stop_requested:
                    return
                self._writer_connected = True
            os.set_blocking(fifo_fd, False)

            while True:
                with self._lock:
                    if (
                        self._stop_requested
                        or self._stream_eof
                        or self._overflowed
                        or self._read_error is not None
                    ):
                        break
                    stop_r = self._stop_r
                try:
                    ready, _, _ = select.select([fifo_fd, stop_r], [], [], 0.1)
                except (OSError, ValueError) as error:
                    with self._lock:
                        if not self._stop_requested:
                            self._read_error = f"strace FIFO select error: {error}"
                    break
                if stop_r in ready:
                    try:
                        os.read(stop_r, 64)
                    except OSError:
                        pass
                    self._drain_fd(fifo_fd)
                    break
                if fifo_fd in ready:
                    self._drain_fd(fifo_fd, max_bytes=65536)
        finally:
            if fifo_fd is not None:
                try:
                    os.close(fifo_fd)
                except OSError:
                    pass
            self._open_done.set()
            self._done_event.set()

    @property
    def overflowed(self) -> bool:
        with self._lock:
            return self._overflowed

    @property
    def overflow_reason(self) -> str | None:
        with self._lock:
            return self._overflow_reason

    @property
    def read_error(self) -> str | None:
        with self._lock:
            return self._read_error

    @property
    def stream_eof(self) -> bool:
        with self._lock:
            return self._stream_eof

    @property
    def thread_alive(self) -> bool:
        return self._thread.is_alive()

    def wait_until_eof(self, timeout_secs: float = 5.0) -> bool:
        self._done_event.wait(timeout=timeout_secs)
        return self.stream_eof

    def summarize(self) -> dict[str, Any]:
        with self._lock:
            return self._analyzer.summarize(
                total_bytes=self._total_bytes,
                stream_eof=self._stream_eof,
                overflowed=self._overflowed,
                overflow_reason=self._overflow_reason,
                writer_connected=self._writer_connected,
                trace_sha256=self._sha256.hexdigest(),
                read_error=self._read_error,
            )

    def close(self, join_timeout_secs: float = 5.0) -> None:
        with self._lock:
            if self._closed:
                return
            self._stop_requested = True
            stop_w = self._stop_w
        try:
            os.write(stop_w, b"x")
        except OSError:
            pass
        deadline = time.monotonic() + join_timeout_secs
        while self._thread.is_alive() and time.monotonic() < deadline:
            if not self._open_done.is_set():
                try:
                    wake_fd = os.open(self._fifo_path, os.O_WRONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
                except OSError:
                    pass
                else:
                    try:
                        os.close(wake_fd)
                    except OSError:
                        pass
            self._thread.join(timeout=0.05)
        alive = self._thread.is_alive()
        with self._lock:
            self._closed = True
            self._done_event.set()
            if not alive:
                self._flush_partial_locked()
                for fd in (self._stop_r, self._stop_w):
                    try:
                        os.close(fd)
                    except OSError:
                        pass
        if alive:
            raise worker_qual.QualificationError(
                f"bounded strace reader thread did not join within {join_timeout_secs:.1f}s"
            )


def validate_trace_completeness_and_zero_access(
    trace_summary: dict[str, Any],
    analyzer: ObserverTraceAnalyzer,
    verified_node_pid: int | None,
    strace_exit_code: int,
    forced_kill: bool,
) -> None:
    if forced_kill:
        raise worker_qual.QualificationError(
            "observer trace cannot qualify after forced-kill cleanup"
        )
    if strace_exit_code != 0:
        raise worker_qual.QualificationError(
            f"strace wrapper exited with non-zero status {strace_exit_code}"
        )
    if trace_summary.get("read_error") is not None:
        raise worker_qual.QualificationError(
            f"strace FIFO capture encountered a read error: {trace_summary.get('read_error')}"
        )
    if trace_summary.get("overflowed") is True:
        raise worker_qual.QualificationError(
            trace_summary.get("overflow_reason") or "strace trace stream overflowed"
        )
    if trace_summary.get("writer_connected") is not True or trace_summary.get("stream_eof") is not True:
        raise worker_qual.QualificationError(
            "incomplete strace stream: tracer did not complete and close cleanly"
        )
    if int(trace_summary.get("total_lines", 0)) <= 0 or int(trace_summary.get("total_bytes", 0)) <= 0:
        raise worker_qual.QualificationError("empty strace trace; refusing to treat missing trace as zero")
    if int(trace_summary.get("syscall_lines", 0)) <= 0:
        raise worker_qual.QualificationError(
            "strace trace contains zero parsed syscall lines; refusing incomplete capture"
        )
    if int(trace_summary.get("malformed_line_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace contains {trace_summary.get('malformed_line_count')} malformed/unparseable line(s)"
        )
    if int(trace_summary.get("truncated_line_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace contains {trace_summary.get('truncated_line_count')} truncated line(s)"
        )
    if int(trace_summary.get("truncated_string_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace contains {trace_summary.get('truncated_string_count')} truncated path string(s)"
        )
    if int(trace_summary.get("pending_unfinished_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace left {trace_summary.get('pending_unfinished_count')} unfinished syscall(s) unresumed"
        )
    if int(trace_summary.get("unfinished_mismatch_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace had {trace_summary.get('unfinished_mismatch_count')} mismatched unfinished/resumed record(s)"
        )
    if int(trace_summary.get("ambiguous_unprefixed_event_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace contained {trace_summary.get('ambiguous_unprefixed_event_count')} ambiguous unprefixed event(s) with multiple live threads"
        )
    if trace_summary.get("execve_target_matched") is not True:
        raise worker_qual.QualificationError(
            "strace trace did not record execve of the verified candidate arc-node binary"
        )
    if int(trace_summary.get("unexpected_execve_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"observer unexpectedly executed child program(s): {trace_summary.get('unexpected_execve_basenames')}"
        )
    if int(trace_summary.get("detached_events", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace detached mid-run ({trace_summary.get('detached_events')} event(s)); trace is incomplete"
        )
    if int(trace_summary.get("strace_error_lines", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace reported {trace_summary.get('strace_error_lines')} diagnostic error line(s)"
        )
    if int(trace_summary.get("killed_signal_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"traced observer was killed by signal(s): {trace_summary.get('killed_signals')}"
        )
    if int(trace_summary.get("nonzero_exit_count", 0)) != 0:
        raise worker_qual.QualificationError(
            "traced observer recorded a non-zero exit status in strace"
        )
    if analyzer.total_unprefixed_exits > 1:
        raise worker_qual.QualificationError(
            f"strace trace recorded {analyzer.total_unprefixed_exits} unprefixed exit markers; expected at most 1"
        )
    if int(trace_summary.get("unclosed_pid_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"strace trace missing exit marker for {trace_summary.get('unclosed_pid_count')} traced thread/process(es)"
        )
    if trace_summary.get("sigterm_observed") is not True:
        raise worker_qual.QualificationError(
            "strace trace did not record SIGTERM delivery to traced observer process"
        )

    clean_root_exit = False
    if verified_node_pid is not None and analyzer.pid_exit_codes.get(verified_node_pid) == 0:
        clean_root_exit = True
    elif (
        (verified_node_pid is None or verified_node_pid not in analyzer.observed_pids)
        and analyzer.unprefixed_exit_codes == [0]
    ):
        clean_root_exit = True
    if not clean_root_exit:
        raise worker_qual.QualificationError(
            "strace trace missing clean exit code 0 completion marker for traced arc-node process"
        )

    if int(trace_summary.get("model_access_count", 0)) != 0:
        raise worker_qual.QualificationError(
            f"observer touched model path(s) despite --no-model-autodiscovery: "
            f"count={trace_summary['model_access_count']} "
            f"categories={trace_summary.get('model_access_by_category')}"
        )


def classify_peer_request(
    method: str,
    clean_path: str,
    content_length: int,
    summary: dict[str, Any] | None,
) -> tuple[bool, str | None]:
    if method not in PERMITTED_PEER_METHODS:
        return False, f"forbidden_method:{method}"
    if clean_path in FORBIDDEN_PEER_PATHS:
        return False, f"forbidden_path:{clean_path}"
    for prefix in FORBIDDEN_PEER_PATH_PREFIXES:
        if clean_path.startswith(prefix):
            return False, f"forbidden_path_prefix:{prefix}"
    if content_length > 0 or summary is not None:
        return False, "forbidden_request_body_on_observer_read"
    return True, None


class LoopbackObserverPeer:
    def __init__(
        self,
        peer_address_hex: str = worker_qual.FAKE_COORDINATOR_ADDRESS_HEX,
        request_timeout_secs: float = DEFAULT_PEER_REQUEST_TIMEOUT_SECS,
        max_body_bytes: int = MAX_PEER_REQUEST_BODY_BYTES,
        max_captured_requests: int = MAX_CAPTURED_PEER_REQUESTS,
    ) -> None:
        normalized_addr = worker_qual.normalize_bare_hex64(peer_address_hex, "peer_address_hex")
        if normalized_addr == "00" * 32:
            raise worker_qual.QualificationError("peer_address_hex must be non-zero")
        if request_timeout_secs <= 0 or max_body_bytes <= 0 or max_captured_requests <= 0:
            raise ValueError("loopback peer bounds must be positive")

        self.peer_address_hex = normalized_addr
        self.request_timeout_secs = request_timeout_secs
        self.max_body_bytes = max_body_bytes
        self.max_captured_requests = max_captured_requests

        self._lock = threading.Lock()
        self._requests: list[dict[str, Any]] = []
        self._total_requests = 0
        self._permitted_get_count = 0
        self._forbidden_count = 0
        self._overflowed = False

        self._conn_lock = threading.Lock()
        self._active_sockets: set[socket.socket] = set()
        self._active_threads: set[threading.Thread] = set()
        self._closing = False
        self._closed = False

        owner = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def setup(self) -> None:
                super().setup()
                self.connection.settimeout(owner.request_timeout_secs)
                self.close_connection = True

            def log_message(self, format_str: str, *args: Any) -> None:
                return None

            def _send_json(self, status_code: int, payload: dict[str, Any]) -> None:
                self.close_connection = True
                encoded = json.dumps(payload).encode("utf-8")
                self.send_response(status_code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.send_header("Connection", "close")
                try:
                    self.end_headers()
                    if self.command != "HEAD":
                        self.wfile.write(encoded)
                except (BrokenPipeError, ConnectionResetError):
                    return

            def _read_bounded_body(
                self,
                deadline: float,
            ) -> tuple[bytes, int, int | None, str | None]:
                if self.headers.get("Transfer-Encoding") is not None:
                    return b"", -1, 400, "Transfer-Encoding is not permitted"
                raw_values = self.headers.get_all("Content-Length") or []
                if not raw_values:
                    return b"", 0, None, None
                if len(raw_values) > 1:
                    return b"", -1, 400, "duplicate Content-Length headers"
                raw_cl = raw_values[0].strip()
                if not raw_cl or not raw_cl.isascii() or not raw_cl.isdigit():
                    return b"", -1, 400, "malformed Content-Length header"
                length = int(raw_cl)
                if length > owner.max_body_bytes:
                    return b"", length, 413, "Content-Length exceeds bound"
                if length == 0:
                    return b"", 0, None, None
                buf = bytearray()
                while len(buf) < length:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0:
                        return b"", length, 408, "request body read timed out"
                    self.connection.settimeout(remaining)
                    try:
                        chunk = self.rfile.read1(min(4096, length - len(buf)))
                    except (socket.timeout, TimeoutError):
                        return b"", length, 408, "request body read timed out"
                    except OSError:
                        return b"", length, 400, "connection closed during request body read"
                    if not chunk:
                        return b"", length, 400, "truncated request body"
                    buf.extend(chunk)
                return bytes(buf), length, None, None

            def _record(
                self,
                method: str,
                clean_path: str,
                content_length: int,
                permitted: bool,
                reason: str | None,
                response_status: int,
                summary: dict[str, Any] | None,
            ) -> None:
                entry = {
                    "utc": worker_qual.utc_now(),
                    "method": method,
                    "path": clean_path,
                    "content_length": content_length,
                    "permitted": permitted,
                    "reason": reason,
                    "response_status": response_status,
                    "signed_envelope_present": bool(
                        isinstance(summary, dict) and summary.get("signature_present") is True
                    ),
                }
                with owner._lock:
                    owner._total_requests += 1
                    entry["index"] = owner._total_requests
                    if permitted:
                        owner._permitted_get_count += 1
                    else:
                        owner._forbidden_count += 1
                    if len(owner._requests) < owner.max_captured_requests:
                        owner._requests.append(entry)
                    else:
                        owner._overflowed = True

            def _handle(self, method: str) -> None:
                deadline = time.monotonic() + owner.request_timeout_secs
                clean_path = urlparse(self.path).path
                raw_body = b""
                content_length = 0
                has_body_headers = (
                    self.headers.get("Content-Length") is not None
                    or self.headers.get("Transfer-Encoding") is not None
                )
                if method not in PERMITTED_PEER_METHODS or has_body_headers:
                    raw_body, content_length, err_status, err_msg = self._read_bounded_body(
                        deadline
                    )
                    if err_status is not None:
                        self._record(method, clean_path, content_length, False, err_msg, err_status, None)
                        self._send_json(err_status, {"error": err_msg or "invalid request"})
                        return

                summary = (
                    worker_qual.summarize_coordinator_request_body(raw_body)
                    if raw_body
                    else None
                )
                permitted, reason = classify_peer_request(method, clean_path, content_length, summary)
                if not permitted:
                    self._record(method, clean_path, content_length, False, reason, 403, summary)
                    self._send_json(
                        403,
                        {"error": "observer qualification peer forbids mutating or worker claims"},
                    )
                    return

                payloads: dict[str, dict[str, Any]] = {
                    "/network/info": {
                        "validator_address": f"0x{owner.peer_address_hex}",
                        "recovery_active": False,
                        "transaction_domain": None,
                    },
                    "/health": {"status": "ok"},
                    "/community/list": {"workers": [], "count": 0, "registered": 0},
                    "/shards": {"shards": []},
                }
                payload = payloads.get(clean_path, {"ok": True})
                self._record(method, clean_path, content_length, True, None, 200, None)
                self._send_json(200, payload)

            def do_GET(self) -> None:
                self._handle("GET")

            def do_HEAD(self) -> None:
                self._handle("HEAD")

            def do_POST(self) -> None:
                self._handle("POST")

            def do_PUT(self) -> None:
                self._handle("PUT")

            def do_PATCH(self) -> None:
                self._handle("PATCH")

            def do_DELETE(self) -> None:
                self._handle("DELETE")

        class TrackedPeerServer(http.server.ThreadingHTTPServer):
            allow_reuse_address = True
            daemon_threads = False
            block_on_close = False

            def process_request(self, request: Any, client_address: Any) -> None:
                with owner._conn_lock:
                    if owner._closing:
                        try:
                            request.close()
                        except OSError:
                            pass
                        return
                    owner._active_sockets.add(request)
                    worker = threading.Thread(
                        target=self.process_request_thread,
                        args=(request, client_address),
                        daemon=False,
                    )
                    owner._active_threads.add(worker)
                    worker.start()

            def process_request_thread(self, request: Any, client_address: Any) -> None:
                current = threading.current_thread()
                try:
                    super().process_request_thread(request, client_address)
                except OSError:
                    pass
                finally:
                    with owner._conn_lock:
                        owner._active_sockets.discard(request)
                        owner._active_threads.discard(current)

        self._server = TrackedPeerServer(("127.0.0.1", 0), Handler)
        host, port = self._server.server_address
        self.host = str(host)
        self.port = int(port)
        self.base_url = f"http://{self.host}:{self.port}"
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            kwargs={"poll_interval": 0.05},
            daemon=False,
        )
        self._thread.start()

    def snapshot(self) -> dict[str, Any]:
        with self._lock:
            return {
                "total_requests": self._total_requests,
                "permitted_get_count": self._permitted_get_count,
                "forbidden_request_count": self._forbidden_count,
                "max_captured_requests": self.max_captured_requests,
                "overflowed": self._overflowed,
                "requests": json.loads(json.dumps(self._requests)),
            }

    def close(self, timeout_secs: float = 5.0) -> None:
        deadline = time.monotonic() + timeout_secs
        with self._conn_lock:
            if self._closed:
                return
            self._closing = True
            sockets_to_abort = list(self._active_sockets)
        self._server.shutdown()
        for sock in sockets_to_abort:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass
        self._server.server_close()
        self._thread.join(timeout=max(0.05, deadline - time.monotonic()))
        with self._conn_lock:
            threads_to_join = list(self._active_threads)
        for worker in threads_to_join:
            worker.join(timeout=max(0.05, deadline - time.monotonic()))
        lingering = [worker for worker in threads_to_join if worker.is_alive()]
        with self._conn_lock:
            if not self._thread.is_alive() and not lingering:
                self._closed = True
        if self._thread.is_alive() or lingering:
            raise worker_qual.QualificationError(
                f"loopback observer peer failed to join all threads within {timeout_secs:.1f}s "
                f"(server_alive={self._thread.is_alive()}, lingering_handlers={len(lingering)})"
            )


def validate_observer_peer_traffic(traffic_snapshot: dict[str, Any]) -> None:
    if traffic_snapshot.get("overflowed") is True:
        raise worker_qual.QualificationError(
            "loopback observer peer request log overflowed; refusing unobserved traffic"
        )
    forbidden = int(traffic_snapshot.get("forbidden_request_count", 0))
    requests = traffic_snapshot.get("requests")
    if not isinstance(requests, list):
        raise worker_qual.QualificationError("peer traffic snapshot missing requests list")
    if int(traffic_snapshot.get("total_requests", -1)) != len(requests):
        raise worker_qual.QualificationError(
            "peer traffic snapshot total_requests differs from retained requests count"
        )
    bad_entries = [item for item in requests if item.get("permitted") is not True]
    if forbidden != 0 or bad_entries:
        first = bad_entries[0] if bad_entries else {}
        raise worker_qual.QualificationError(
            f"observer emitted forbidden mutating/community request(s) under --no-community: "
            f"count={max(forbidden, len(bad_entries))} "
            f"first={first.get('method')} {first.get('path')} ({first.get('reason')})"
        )


def validate_observer_health(
    result: worker_qual.HttpResult,
    expected_version: str,
    expected_binary_sha256: str,
    require_binary_sha256: bool = True,
) -> None:
    if result.status != 200:
        raise worker_qual.QualificationError(
            f"observer /health returned HTTP {result.status}, expected 200"
        )
    body = result.json_body
    if not isinstance(body, dict):
        raise worker_qual.QualificationError("observer /health body is not a JSON object")
    status_value = body.get("status")
    if not isinstance(status_value, str) or not status_value or status_value == "loading":
        raise worker_qual.QualificationError(
            f"observer /health must not enter loading state, got status={status_value!r}"
        )
    if body.get("startup_phase") is not None:
        raise worker_qual.QualificationError(
            f"observer /health must omit startup_phase, got {body.get('startup_phase')!r}"
        )
    if body.get("version") != expected_version:
        raise worker_qual.QualificationError(
            f"observer /health version mismatch: expected {expected_version!r}, got {body.get('version')!r}"
        )
    if body.get("chain_participation_enabled") is not False:
        raise worker_qual.QualificationError(
            "observer /health must report chain_participation_enabled=false"
        )
    if body.get("peers") != 0:
        raise worker_qual.QualificationError(
            f"observer /health must report peers=0, got {body.get('peers')!r}"
        )
    raw_binary_sha = body.get("binary_sha256")
    if raw_binary_sha is not None or require_binary_sha256:
        observed_sha = worker_qual.normalize_bare_hex64(
            raw_binary_sha,
            "observer /health binary_sha256",
        )
        if observed_sha != expected_binary_sha256:
            raise worker_qual.QualificationError(
                f"observer /health binary_sha256 mismatch: expected {expected_binary_sha256}, got {observed_sha}"
            )
    features = body.get("features")
    if not isinstance(features, list) or "candle" not in features:
        raise worker_qual.QualificationError(
            f"observer /health features must include 'candle', got {features!r}"
        )
    for forbidden in ("benchmark-tools", "native-test-executor"):
        if forbidden in features:
            raise worker_qual.QualificationError(
                f"candidate binary must not enable test feature {forbidden!r}"
            )


def validate_observer_readiness(result: worker_qual.HttpResult) -> None:
    if result.status != 200:
        raise worker_qual.QualificationError(
            f"observer /inference/readiness returned HTTP {result.status}, expected 200"
        )
    dispatch_header = result.headers.get("x-arc-community-dispatch")
    if dispatch_header != "model_identity_unavailable":
        raise worker_qual.QualificationError(
            f"observer /inference/readiness x-arc-community-dispatch must be "
            f"'model_identity_unavailable', got {dispatch_header!r}"
        )
    body = result.json_body
    if not isinstance(body, dict):
        raise worker_qual.QualificationError("observer /inference/readiness body is not a JSON object")
    if set(body.keys()) != worker_qual.EXACT_READINESS_KEYS:
        raise worker_qual.QualificationError(
            f"observer /inference/readiness keys mismatch: got {sorted(body.keys())}"
        )
    if body["schema"] != "arc.inference.readiness.v1":
        raise worker_qual.QualificationError(
            f"observer /inference/readiness schema mismatch: {body['schema']!r}"
        )
    for false_field in (
        "safe_to_dispatch",
        "community_dispatch_ready",
        "local_model_ready",
        "sharded_pipeline_ready",
    ):
        if body[false_field] is not False:
            raise worker_qual.QualificationError(
                f"observer /inference/readiness {false_field} must be false (no resident model)"
            )
    if body["live_community_workers"] != 0:
        raise worker_qual.QualificationError(
            f"observer /inference/readiness live_community_workers must be 0, got {body['live_community_workers']!r}"
        )
    if body["model_id"] is not None:
        raise worker_qual.QualificationError(
            f"observer /inference/readiness model_id must be null (no resident model), got {body['model_id']!r}"
        )
    if body["required_community_execution_profile"] != worker_qual.CANONICAL_EXECUTION_PROFILE:
        raise worker_qual.QualificationError(
            "observer /inference/readiness required_community_execution_profile mismatch"
        )
    if body["mutation_free_observation"] is not True:
        raise worker_qual.QualificationError(
            "observer /inference/readiness mutation_free_observation must be true"
        )


def validate_observer_worker_status_absent(result: worker_qual.HttpResult) -> None:
    if result.status != 404:
        raise worker_qual.QualificationError(
            f"observer {worker_qual.WORKER_STATUS_PATH} must return HTTP 404 when --no-community is set, "
            f"got HTTP {result.status}"
        )


def redact_text(text: str, replacements: tuple[tuple[str, str], ...]) -> str:
    result = text
    ordered = sorted(
        ((needle, label) for needle, label in replacements if needle),
        key=lambda item: len(item[0]),
        reverse=True,
    )
    for needle, label in ordered:
        result = result.replace(needle, label)
    return result


def build_redaction_rules(
    private_dir: Path,
    isolated_home: Path,
    isolated_tmp: Path,
    data_dir: Path,
    observer_cwd: Path,
    source_model_path: Path,
    trace_fifo_path: Path,
    identity: worker_qual.PersistentIdentity | None,
    extra_private_paths: tuple[tuple[str, str], ...] = (),
) -> tuple[tuple[str, str], ...]:
    rules: list[tuple[str, str]] = []
    if identity is not None:
        rules.append((identity.secret_key_hex, "<redacted_secret>"))
        rules.append((identity.secret_key_hex.upper(), "<redacted_secret>"))
        rules.append((str(identity.keyfile_path), "<redacted_keyfile>"))
    rules.extend(extra_private_paths)
    rules.extend(
        [
            (str(trace_fifo_path), "<redacted_trace_fifo>"),
            (str(source_model_path), "<redacted_source_model>"),
            (str(source_model_path.parent), "<redacted_source_model_dir>"),
            (str(isolated_home / ".arc-models" / "llama2-7b.gguf"), "<isolated_home>/.arc-models/llama2-7b.gguf"),
            (str(isolated_home / ".arc-models"), "<isolated_home>/.arc-models"),
            (str(isolated_home), "<isolated_home>"),
            (str(isolated_tmp), "<isolated_tmp>"),
            (str(data_dir), "<observer_data_dir>"),
            (str(observer_cwd), "<observer_cwd>"),
            (str(private_dir), "<private_dir>"),
        ]
    )
    return tuple(dict.fromkeys(rules))


def purge_evidence_directory(evidence_dir: Path) -> None:
    if evidence_dir.is_symlink() or not evidence_dir.is_dir():
        return
    for entry in list(evidence_dir.iterdir()):
        if entry.is_symlink() or not entry.is_dir():
            entry.unlink()
        else:
            shutil.rmtree(entry)


def assert_evidence_privacy_and_bounds(
    evidence_dir: Path,
    forbidden_secrets: tuple[str, ...],
    forbidden_paths: tuple[str, ...],
    max_file_bytes: int = MAX_EVIDENCE_FILE_BYTES,
    max_total_bytes: int = MAX_TOTAL_EVIDENCE_BYTES,
) -> dict[str, Any]:
    worker_qual.assert_no_secrets_in_directory(evidence_dir, forbidden_secrets)
    lowered_paths = [
        item.lower().encode("utf-8") for item in forbidden_paths if item and len(item) >= 2
    ]
    file_count = 0
    total_bytes = 0
    for path in sorted(evidence_dir.rglob("*")):
        if path.is_symlink():
            raise worker_qual.QualificationError(
                f"evidence directory must not contain symlinks: {path.name}"
            )
        if not path.is_file():
            continue
        file_count += 1
        lowered_name = path.name.lower()
        for suffix in FORBIDDEN_EVIDENCE_SUFFIXES:
            if lowered_name.endswith(suffix):
                raise worker_qual.QualificationError(
                    f"forbidden artifact type retained in evidence directory: {path.name}"
                )
        size = path.stat().st_size
        if size > max_file_bytes:
            raise worker_qual.QualificationError(
                f"evidence file {path.name} exceeds byte cap ({size} > {max_file_bytes})"
            )
        total_bytes += size
        if total_bytes > max_total_bytes:
            raise worker_qual.QualificationError(
                f"total evidence directory size exceeds cap ({total_bytes} > {max_total_bytes})"
            )
        raw = path.read_bytes()
        lowered_blob = raw.lower()
        for forbidden_path in lowered_paths:
            if forbidden_path in lowered_blob:
                raise worker_qual.QualificationError(
                    f"private path leaked into evidence file {path.name}; refusing artifact"
                )
        for marker in RAW_TRACE_LINE_MARKERS:
            if marker in raw:
                raise worker_qual.QualificationError(
                    f"raw strace trace output leaked into evidence file {path.name}; refusing artifact"
                )
    return {
        "file_count": file_count,
        "total_bytes": total_bytes,
        "max_file_bytes": max_file_bytes,
        "max_total_bytes": max_total_bytes,
        "redacted_no_raw_traces_or_private_paths": True,
    }


def wait_for_observer_ready(
    supervisor: OwnedTracedObserver,
    log_capture: worker_qual.BoundedPipeLogCapture,
    trace_capture: BoundedFifoTraceCapture,
    peer_server: LoopbackObserverPeer,
    rpc_port: int,
    started_monotonic: float,
    expected_version: str,
    expected_binary_sha256: str,
    ready_timeout_secs: float,
) -> tuple[float, worker_qual.HttpResult, VerifiedProcess]:
    deadline = started_monotonic + ready_timeout_secs
    last_error = "no response yet"
    verified_child: VerifiedProcess | None = None

    while time.monotonic() < deadline:
        if log_capture.overflowed:
            raise worker_qual.QualificationError(
                log_capture.overflow_reason or "observer log overflowed during startup"
            )
        if trace_capture.read_error is not None:
            raise worker_qual.QualificationError(trace_capture.read_error)
        if trace_capture.overflowed:
            raise worker_qual.QualificationError(
                trace_capture.overflow_reason or "observer strace stream overflowed during startup"
            )
        validate_observer_peer_traffic(peer_server.snapshot())
        rc = supervisor.poll_leader_nondestructive()
        if rc is not None:
            raise worker_qual.QualificationError(
                f"traced observer exited prematurely with code {rc} before answering /health"
            )
        if verified_child is None:
            verified_child = supervisor.acquire_and_verify_child()
        try:
            result = worker_qual.http_request(rpc_port, "GET", "/health", timeout_secs=2.0)
            elapsed = time.monotonic() - started_monotonic
            body = result.json_body
            if (
                result.status == 200
                and isinstance(body, dict)
                and body.get("binary_sha256") is None
            ):
                validate_observer_health(
                    result,
                    expected_version=expected_version,
                    expected_binary_sha256=expected_binary_sha256,
                    require_binary_sha256=False,
                )
                last_error = "observer /health answered 200 while build_identity binary_sha256 is still computing"
                time.sleep(0.1)
                continue
            validate_observer_health(
                result,
                expected_version=expected_version,
                expected_binary_sha256=expected_binary_sha256,
                require_binary_sha256=True,
            )
            if verified_child is None:
                verified_child = supervisor.acquire_and_verify_child()
            if verified_child is None:
                raise worker_qual.QualificationError(
                    "observer answered /health but exact native arc-node descendant pidfd could not be verified"
                )
            return elapsed, result, verified_child
        except (OSError, http.client.HTTPException) as error:
            last_error = str(error)
            time.sleep(0.15)
    raise worker_qual.QualificationError(
        f"observer did not answer ready /health within {ready_timeout_secs:.1f}s: {last_error}"
    )


def run_observer_model_policy_phase(
    node_binary: Path,
    strace_binary: Path,
    pins: worker_qual.RepoPins,
    expected_version: str,
    binary_info: dict[str, Any],
    data_dir: Path,
    observer_cwd: Path,
    isolated_home: Path,
    genesis_path: Path,
    identity: worker_qual.PersistentIdentity,
    staged_fixture: StagedModelFixture,
    peer_server: LoopbackObserverPeer,
    child_env: dict[str, str],
    trace_fifo_path: Path,
    trace_summary_path: Path,
    redacted_log_path: Path,
    redaction_rules: tuple[tuple[str, str], ...],
    ready_timeout_secs: float,
    observation_secs: float,
    sigterm_timeout_secs: float,
    post_exit_settle_secs: float,
    signal_guard: worker_qual.TerminationSignalGuard | None = None,
) -> tuple[dict[str, Any], dict[str, Any], dict[str, Any]]:
    require_linux_supervision_primitives()
    parent_fd_audit = inspect_proc_fds_and_maps_for_models(
        pid_label="qualification parent process",
        proc_entry=Path("/proc/self"),
        isolated_home=isolated_home,
        staged_model_path=staged_fixture.staged_path,
        source_model_path=staged_fixture.source_path,
        model_file_name=pins.model_file_name,
        observer_cwd=observer_cwd,
    )

    rpc_port = worker_qual.pick_ephemeral_loopback_port()
    observer_cmd = build_observer_command(
        node_binary=node_binary,
        rpc_port=rpc_port,
        data_dir=data_dir,
        genesis_path=genesis_path,
        keyfile_path=identity.keyfile_path,
        peer_url=peer_server.base_url,
    )
    strace_cmd = build_strace_command(
        strace_binary=strace_binary,
        trace_output_path=trace_fifo_path,
        observer_cmd=observer_cmd,
    )

    if trace_fifo_path.exists() or trace_fifo_path.is_symlink():
        raise worker_qual.QualificationError("refusing to reuse existing strace FIFO")
    analyzer = ObserverTraceAnalyzer(
        expected_node_binary=node_binary,
        isolated_home=isolated_home,
        staged_model_path=staged_fixture.staged_path,
        source_model_path=staged_fixture.source_path,
        model_file_name=pins.model_file_name,
        observer_cwd=observer_cwd,
    )

    proc: subprocess.Popen[Any] | None = None
    supervisor: OwnedTracedObserver | None = None
    supervisor_lock = threading.Lock()
    log_capture: worker_qual.BoundedPipeLogCapture | None = None
    trace_capture: BoundedFifoTraceCapture | None = None
    log_meta: dict[str, Any] = {}
    trace_summary: dict[str, Any] = {}

    def on_bounded_overflow() -> None:
        with supervisor_lock:
            active = supervisor
        if active is not None:
            active.request_overflow_abort()

    try:
        started_monotonic = time.monotonic()
        with signal_guard.defer_interruptions() if signal_guard is not None else nullcontext():
            os.mkfifo(trace_fifo_path, 0o600)
            trace_capture = BoundedFifoTraceCapture(
                fifo_path=trace_fifo_path,
                analyzer=analyzer,
                max_total_bytes=MAX_TRACE_BYTES,
                max_total_lines=MAX_TRACE_LINES,
                on_overflow=on_bounded_overflow,
            )
            proc = subprocess.Popen(
                strace_cmd,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                env=child_env,
                cwd=str(observer_cwd),
                start_new_session=True,
                close_fds=True,
            )
            assert proc.stdout is not None
            active_supervisor = OwnedTracedObserver(
                proc=proc,
                expected_tracer_binary=strace_binary,
                expected_child_binary=node_binary,
            )
            with supervisor_lock:
                supervisor = active_supervisor
            log_capture = worker_qual.BoundedPipeLogCapture(
                pipe_stream=proc.stdout,
                phase_name="observer",
                tracked_markers=OBSERVER_TRACKED_LOG_MARKERS,
                on_overflow=on_bounded_overflow,
            )

        ready_elapsed, ready_health, verified_child = wait_for_observer_ready(
            supervisor=active_supervisor,
            log_capture=log_capture,
            trace_capture=trace_capture,
            peer_server=peer_server,
            rpc_port=rpc_port,
            started_monotonic=started_monotonic,
            expected_version=expected_version,
            expected_binary_sha256=binary_info["sha256"],
            ready_timeout_secs=ready_timeout_secs,
        )
        active_supervisor.verify_tracer_identity()
        pre_window_fd_audit = active_supervisor.audit_child_fds_and_maps(
            isolated_home=isolated_home,
            staged_model_path=staged_fixture.staged_path,
            source_model_path=staged_fixture.source_path,
            model_file_name=pins.model_file_name,
            observer_cwd=observer_cwd,
        )

        node_info = worker_qual.http_request(rpc_port, "GET", "/node/info", timeout_secs=5.0)
        worker_qual.validate_ready_node_info(
            node_info,
            expected_version=expected_version,
            expected_address_hex=identity.address_hex,
        )
        readiness = worker_qual.http_request(rpc_port, "GET", "/inference/readiness", timeout_secs=5.0)
        validate_observer_readiness(readiness)
        worker_status = worker_qual.http_request(
            rpc_port,
            "GET",
            worker_qual.WORKER_STATUS_PATH,
            timeout_secs=5.0,
        )
        validate_observer_worker_status_absent(worker_status)

        observe_deadline = time.monotonic() + observation_secs
        while time.monotonic() < observe_deadline:
            if log_capture.overflowed:
                raise worker_qual.QualificationError(
                    log_capture.overflow_reason or "observer log overflowed during observation window"
                )
            if trace_capture.read_error is not None:
                raise worker_qual.QualificationError(trace_capture.read_error)
            if trace_capture.overflowed:
                raise worker_qual.QualificationError(
                    trace_capture.overflow_reason or "observer strace stream overflowed during observation window"
                )
            validate_observer_peer_traffic(peer_server.snapshot())
            rc = active_supervisor.poll_leader_nondestructive()
            if rc is not None:
                raise worker_qual.QualificationError(
                    f"observer exited prematurely with code {rc} during observation window"
                )
            time.sleep(min(0.25, max(0.05, observe_deadline - time.monotonic())))

        post_window_health = worker_qual.http_request(rpc_port, "GET", "/health", timeout_secs=5.0)
        validate_observer_health(
            post_window_health,
            expected_version=expected_version,
            expected_binary_sha256=binary_info["sha256"],
        )
        post_window_readiness = worker_qual.http_request(
            rpc_port,
            "GET",
            "/inference/readiness",
            timeout_secs=5.0,
        )
        validate_observer_readiness(post_window_readiness)
        post_window_fd_audit = active_supervisor.audit_child_fds_and_maps(
            isolated_home=isolated_home,
            staged_model_path=staged_fixture.staged_path,
            source_model_path=staged_fixture.source_path,
            model_file_name=pins.model_file_name,
            observer_cwd=observer_cwd,
        )

        sigterm_sent_monotonic = time.monotonic()
        teardown = active_supervisor.shutdown_and_reap(
            grace_secs=sigterm_timeout_secs,
            descendant_drain_secs=DEFAULT_DESCENDANT_DRAIN_SECS,
            kill_wait_secs=DEFAULT_KILL_WAIT_SECS,
        )
        sigterm_exit_elapsed = time.monotonic() - sigterm_sent_monotonic

        pipe_eof = log_capture.drain_until_eof(timeout_secs=5.0)
        log_capture.close(join_timeout_secs=5.0)
        trace_eof = trace_capture.wait_until_eof(timeout_secs=5.0)
        trace_capture.close(join_timeout_secs=5.0)

        raw_log_text = log_capture.retained_bytes().decode("utf-8", errors="replace")
        redacted_log_bytes = redact_text(raw_log_text, redaction_rules).encode("utf-8")
        if len(redacted_log_bytes) > MAX_EVIDENCE_FILE_BYTES:
            redacted_log_bytes = redacted_log_bytes[:MAX_EVIDENCE_FILE_BYTES]
        redacted_log_path.write_bytes(redacted_log_bytes)

        seen_markers = log_capture.seen_markers()
        log_meta = {
            "phase": "observer",
            "original_bytes": log_capture.total_bytes_seen,
            "retained_redacted_bytes": len(redacted_log_bytes),
            "overflowed": log_capture.overflowed,
            "overflow_reason": (
                redact_text(log_capture.overflow_reason, redaction_rules)
                if log_capture.overflow_reason
                else None
            ),
            "pipe_eof": pipe_eof,
            "seen_markers": sorted(seen_markers.keys()),
        }
        trace_summary = trace_capture.summarize()

        if log_capture.overflowed:
            raise worker_qual.QualificationError(
                log_capture.overflow_reason or "observer log overflowed"
            )
        if not pipe_eof:
            raise worker_qual.QualificationError(
                "observer stdout pipe did not reach EOF after process exit; descendant kept pipe open"
            )
        if not teardown.reaped or teardown.surviving_descendants or teardown.teardown_errors:
            raise worker_qual.QualificationError(
                f"observer teardown failed cleanly "
                f"(reaped={teardown.reaped}, surviving={len(teardown.surviving_descendants)}, "
                f"errors={'; '.join(teardown.teardown_errors)})"
            )
        if not teardown.signaled_cleanly or teardown.forced_kill:
            raise worker_qual.QualificationError(
                f"observer did not exit cleanly within {sigterm_timeout_secs:.1f}s after pidfd SIGTERM to verified child"
            )
        if teardown.exit_code != 0:
            raise worker_qual.QualificationError(
                f"traced observer exited with non-zero status {teardown.exit_code}"
            )
        worker_qual.verify_loopback_port_released(rpc_port)

        validate_trace_completeness_and_zero_access(
            trace_summary=trace_summary,
            analyzer=analyzer,
            verified_node_pid=verified_child.pid,
            strace_exit_code=teardown.exit_code,
            forced_kill=teardown.forced_kill,
        )
        if not trace_eof:
            raise worker_qual.QualificationError("observer strace FIFO did not reach EOF")

        state_after_exit = worker_qual.snapshot_data_dir_state(data_dir)
        time.sleep(post_exit_settle_secs)
        state_after_settle = worker_qual.snapshot_data_dir_state(data_dir)
        if state_after_exit != state_after_settle:
            raise worker_qual.QualificationError(
                "observer persistent WAL/state files mutated after process exit"
            )
        verify_staged_model_intact(staged_fixture, pins)
        validate_observer_peer_traffic(peer_server.snapshot())

        for marker in OBSERVER_REQUIRED_LOG_MARKERS:
            if marker not in seen_markers:
                raise worker_qual.QualificationError(
                    f"observer log missing required lifecycle marker: {marker!r}"
                )
        for forbidden in OBSERVER_FORBIDDEN_LOG_MARKERS:
            if forbidden in seen_markers:
                raise worker_qual.QualificationError(
                    f"observer log contains forbidden model-load or worker marker: {forbidden!r}"
                )

        lifecycle_report = {
            "rpc_port": rpc_port,
            "verified_tracer_exe_matched": True,
            "verified_native_child_pidfd_bound": True,
            "signaled_verified_child_only": teardown.signaled_cleanly,
            "reaped_cleanly": teardown.reaped,
            "first_ready_health_secs": round(ready_elapsed, 4),
            "observation_window_secs": observation_secs,
            "ready_health": ready_health.json_body,
            "post_window_health": post_window_health.json_body,
            "ready_node_info": node_info.json_body,
            "ready_inference_readiness": readiness.json_body,
            "post_window_inference_readiness": post_window_readiness.json_body,
            "worker_status_http_code": worker_status.status,
            "inherited_fd_audit": {
                "parent_pre_spawn": parent_fd_audit,
                "child_pre_window": pre_window_fd_audit,
                "child_post_window": post_window_fd_audit,
                "close_fds_enforced": True,
            },
            "inference_executed": False,
            "sigterm_exit_secs": round(sigterm_exit_elapsed, 4),
            "exit_code": teardown.exit_code,
            "forced_kill": teardown.forced_kill,
            "pipe_eof": pipe_eof,
            "trace_eof": trace_eof,
            "surviving_descendant_count": len(teardown.surviving_descendants),
            "data_dir_state_after_exit": state_after_exit,
            "post_exit_settle_secs": post_exit_settle_secs,
            "post_exit_state_unchanged": True,
            "required_log_markers_present": list(OBSERVER_REQUIRED_LOG_MARKERS),
            "forbidden_log_markers_absent": list(OBSERVER_FORBIDDEN_LOG_MARKERS),
        }
        return lifecycle_report, log_meta, trace_summary
    finally:
        cleanup_errors: list[str] = []
        deferred_interrupt: worker_qual.QualificationInterrupted | None = None
        with supervisor_lock:
            cleanup_supervisor = supervisor
        if cleanup_supervisor is None and proc is not None:
            for _ in range(2):
                try:
                    cleanup_supervisor = OwnedTracedObserver(
                        proc=proc,
                        expected_tracer_binary=strace_binary,
                        expected_child_binary=node_binary,
                    )
                    break
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"fallback observer supervisor creation failed: {err}")
                    break
        if cleanup_supervisor is not None:
            for teardown_attempt in range(2):
                try:
                    cleanup_supervisor.disarm_overflow_callbacks()
                    if not cleanup_supervisor.reaped:
                        cleanup_teardown = cleanup_supervisor.shutdown_and_reap(
                            grace_secs=5.0,
                            descendant_drain_secs=DEFAULT_DESCENDANT_DRAIN_SECS,
                            kill_wait_secs=DEFAULT_KILL_WAIT_SECS,
                        )
                        if cleanup_teardown.forced_kill:
                            cleanup_errors.append("observer cleanup required forced SIGKILL")
                        if (
                            not cleanup_teardown.reaped
                            or cleanup_teardown.surviving_descendants
                            or cleanup_teardown.teardown_errors
                        ):
                            cleanup_errors.append(
                                f"observer cleanup left unreaped leader or errors "
                                f"(reaped={cleanup_teardown.reaped}, surviving={len(cleanup_teardown.surviving_descendants)}, "
                                f"errors={'; '.join(cleanup_teardown.teardown_errors)})"
                            )
                    break
                except worker_qual.QualificationInterrupted as interrupted:
                    if deferred_interrupt is None:
                        deferred_interrupt = interrupted
                    if cleanup_supervisor.reaped or teardown_attempt == 1:
                        break
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"observer supervised teardown failed: {err}")
                    break
        if trace_capture is not None:
            try:
                trace_capture.close(join_timeout_secs=3.0)
            except worker_qual.QualificationInterrupted as interrupted:
                if deferred_interrupt is None:
                    deferred_interrupt = interrupted
                try:
                    trace_capture.close(join_timeout_secs=2.0)
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"strace reader cleanup failed after interrupt: {err}")
            except CLEANUP_FAILURES as err:
                cleanup_errors.append(f"strace reader cleanup failed: {err}")
            try:
                if not trace_summary_path.exists():
                    worker_qual.write_json_atomic(trace_summary_path, trace_capture.summarize())
            except CLEANUP_FAILURES as err:
                cleanup_errors.append(f"trace summary write failed: {err}")
        if log_capture is not None:
            try:
                log_capture.drain_until_eof(timeout_secs=1.0)
                log_capture.close(join_timeout_secs=3.0)
            except worker_qual.QualificationInterrupted as interrupted:
                if deferred_interrupt is None:
                    deferred_interrupt = interrupted
                try:
                    log_capture.close(join_timeout_secs=2.0)
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"observer log reader cleanup failed after interrupt: {err}")
            except CLEANUP_FAILURES as err:
                cleanup_errors.append(f"observer log reader cleanup failed: {err}")
            try:
                if not redacted_log_path.exists():
                    raw_log = log_capture.retained_bytes().decode("utf-8", errors="replace")
                    redacted_bytes = redact_text(raw_log, redaction_rules).encode("utf-8")
                    redacted_log_path.write_bytes(redacted_bytes[:MAX_EVIDENCE_FILE_BYTES])
            except CLEANUP_FAILURES as err:
                cleanup_errors.append(f"redacted observer log write failed: {err}")
        elif proc is not None and proc.stdout is not None:
            try:
                proc.stdout.close()
            except OSError as err:
                cleanup_errors.append(f"observer stdout pipe close failed: {err}")
        if trace_fifo_path.exists() or trace_fifo_path.is_symlink():
            try:
                trace_fifo_path.unlink()
            except OSError as err:
                cleanup_errors.append(f"failed to remove strace FIFO: {err}")
        try:
            worker_qual.verify_loopback_port_released(rpc_port)
        except worker_qual.QualificationInterrupted as interrupted:
            if deferred_interrupt is None:
                deferred_interrupt = interrupted
        except CLEANUP_FAILURES as err:
            cleanup_errors.append(f"observer RPC port cleanup check failed: {err}")
        if deferred_interrupt is not None:
            raise deferred_interrupt
        if cleanup_errors:
            active_exc = sys.exc_info()[1]
            joined = "; ".join(cleanup_errors)
            if active_exc is None:
                raise worker_qual.QualificationError(joined)
            raise worker_qual.QualificationError(
                f"{active_exc}; cleanup errors: {joined}"
            ) from active_exc


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Remote Linux qualification for --no-model-autodiscovery observer policy"
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parents[2],
    )
    parser.add_argument("--node-binary", type=Path, required=True)
    parser.add_argument("--arc-cli-binary", type=Path, default=None)
    parser.add_argument("--validator-key-file", type=Path, default=None)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--output-dir", type=Path, required=True)
    parser.add_argument("--private-dir", type=Path, required=True)
    parser.add_argument("--candidate-commit", type=str, required=True)
    parser.add_argument("--expected-version", type=str, default=None)
    parser.add_argument("--strace-binary", type=Path, default=None)
    parser.add_argument("--require-blocked-ipv4", action="store_true")
    parser.add_argument("--ready-timeout-secs", type=float, default=DEFAULT_READY_TIMEOUT_SECS)
    parser.add_argument("--observation-secs", type=float, default=DEFAULT_OBSERVATION_SECS)
    parser.add_argument("--sigterm-timeout-secs", type=float, default=DEFAULT_SIGTERM_TIMEOUT_SECS)
    parser.add_argument("--post-exit-settle-secs", type=float, default=DEFAULT_POST_EXIT_SETTLE_SECS)
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(sys.argv[1:] if argv is None else argv)
    repo_root = args.repo_root.resolve()
    pins = worker_qual.load_repo_pins(repo_root)
    validate_observer_source_literals(repo_root)
    candidate_commit = validate_candidate_commit(args.candidate_commit)
    expected_version = validate_expected_version(args.expected_version, pins)
    worker_qual.validate_caller_environment(dict(os.environ))

    if not sys.platform.startswith("linux"):
        raise worker_qual.QualificationError(
            "observer model-policy strace qualification is Linux-only"
        )
    if (
        args.ready_timeout_secs <= 0
        or args.observation_secs <= 0
        or args.sigterm_timeout_secs <= 0
        or args.post_exit_settle_secs < 0
    ):
        raise worker_qual.QualificationError(
            "ready/observation/sigterm timeouts must be positive and post-exit settle must be non-negative"
        )
    if args.output_dir.is_symlink() or args.output_dir.exists():
        raise worker_qual.QualificationError(
            f"refusing to reuse existing or symlinked evidence directory: {args.output_dir}"
        )
    if args.private_dir.is_symlink():
        raise worker_qual.QualificationError(
            f"private directory must not be a symlink: {args.private_dir}"
        )
    worker_qual.ensure_regular_non_symlink(args.model, "pinned source GGUF model")
    raw_private_abs = os.path.abspath(str(args.private_dir))
    raw_model_abs = os.path.abspath(str(args.model))
    raw_model_dir_abs = os.path.dirname(raw_model_abs)
    raw_keyfile_abs = (
        os.path.abspath(str(args.validator_key_file))
        if args.validator_key_file is not None
        else ""
    )
    output_dir = args.output_dir.resolve()
    private_dir = args.private_dir.resolve()
    model_source = args.model.resolve()
    if output_dir.exists() or output_dir.is_symlink():
        raise worker_qual.QualificationError(
            f"refusing to reuse existing evidence directory: {output_dir}"
        )
    ensure_disjoint_directories(output_dir, private_dir, model_source.parent)

    extra_private_paths = tuple(
        (raw_path, label)
        for raw_path, resolved_path, label in (
            (raw_model_abs, str(model_source), "<redacted_source_model>"),
            (raw_model_dir_abs, str(model_source.parent), "<redacted_source_model_dir>"),
            (raw_private_abs, str(private_dir), "<private_dir>"),
            (raw_keyfile_abs, "", "<redacted_keyfile>"),
        )
        if raw_path and raw_path != resolved_path
    )

    output_dir.mkdir(parents=True, exist_ok=False)
    private_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(private_dir, 0o700)

    isolated_home = private_dir / "home"
    isolated_tmp = private_dir / "tmp"
    data_dir = private_dir / "data"
    observer_cwd = private_dir / "cwd"
    trace_dir = private_dir / "trace"
    for directory in (isolated_home, isolated_tmp, data_dir, observer_cwd, trace_dir):
        directory.mkdir(mode=0o700, exist_ok=True)
        os.chmod(directory, 0o700)
    trace_fifo_path = trace_dir / "observer-file-trace.fifo"

    child_env = worker_qual.build_isolated_child_env(dict(os.environ), isolated_home, isolated_tmp)

    summary: dict[str, Any] = {
        "schema": OBSERVER_QUALIFICATION_SCHEMA,
        "started_utc": worker_qual.utc_now(),
        "pass": False,
        "scope_note": OBSERVER_SCOPE_NOTE,
        "candidate_commit": candidate_commit,
        "candidate_version": expected_version,
        "canonical_execution_profile": pins.canonical_execution_profile,
        "inference_executed": False,
    }

    identity: worker_qual.PersistentIdentity | None = None
    peer_server: LoopbackObserverPeer | None = None
    redaction_rules = build_redaction_rules(
        private_dir=private_dir,
        isolated_home=isolated_home,
        isolated_tmp=isolated_tmp,
        data_dir=data_dir,
        observer_cwd=observer_cwd,
        source_model_path=model_source,
        trace_fifo_path=trace_fifo_path,
        identity=None,
        extra_private_paths=extra_private_paths,
    )
    redacted_log_path = output_dir / "observer-redacted.log"
    exit_code = 1

    with worker_qual.TerminationSignalGuard() as signal_guard:
        try:
            strace_binary, strace_version = resolve_strace_binary(args.strace_binary)
            binary_info = worker_qual.verify_binary_artifact(
                args.node_binary,
                "arc-node candidate binary",
            )
            genesis_path = (repo_root / "genesis.toml").resolve()
            genesis_info = {
                "name": genesis_path.name,
                "bytes": genesis_path.stat().st_size,
                "sha256": worker_qual.sha256_file(genesis_path),
            }
            staged_fixture = stage_verified_default_model(
                source_model_path=args.model,
                isolated_home=isolated_home,
                pins=pins,
            )
            provenance = {
                "candidate_commit": candidate_commit,
                "candidate_version": expected_version,
                "arc_node": {
                    "name": args.node_binary.name,
                    "bytes": binary_info["bytes"],
                    "sha256": binary_info["sha256"],
                },
                "model_fixture": staged_fixture.to_redacted_dict(),
                "genesis": genesis_info,
                "strace": {
                    "name": strace_binary.name,
                    "version": strace_version,
                },
            }
            worker_qual.write_json_atomic(output_dir / "provenance.json", provenance)
            summary["provenance"] = provenance

            if args.require_blocked_ipv4:
                blocked_checks = worker_qual.verify_production_ipv4_blocked(pins.production_ipv4s)
                summary["production_ipv4_isolation"] = blocked_checks
            else:
                summary["production_ipv4_isolation"] = "not_probed_by_flag"

            identity = worker_qual.ensure_persistent_keyfile(
                private_dir=private_dir,
                output_dir=output_dir,
                arc_cli_binary=args.arc_cli_binary,
                existing_keyfile=args.validator_key_file,
                child_env=child_env,
            )
            redaction_rules = build_redaction_rules(
                private_dir=private_dir,
                isolated_home=isolated_home,
                isolated_tmp=isolated_tmp,
                data_dir=data_dir,
                observer_cwd=observer_cwd,
                source_model_path=model_source,
                trace_fifo_path=trace_fifo_path,
                identity=identity,
                extra_private_paths=extra_private_paths,
            )
            summary["observer_identity"] = {
                "address": identity.address_hex,
                "public_key": identity.public_key_hex,
            }

            with signal_guard.defer_interruptions():
                peer_server = LoopbackObserverPeer()
            summary["loopback_peer"] = {
                "port": peer_server.port,
                "peer_address": peer_server.peer_address_hex,
                "max_captured_requests": peer_server.max_captured_requests,
            }

            lifecycle_report, log_meta, trace_summary = run_observer_model_policy_phase(
                node_binary=args.node_binary.resolve(),
                strace_binary=strace_binary,
                pins=pins,
                expected_version=expected_version,
                binary_info=binary_info,
                data_dir=data_dir,
                observer_cwd=observer_cwd,
                isolated_home=isolated_home,
                genesis_path=genesis_path,
                identity=identity,
                staged_fixture=staged_fixture,
                peer_server=peer_server,
                child_env=child_env,
                trace_fifo_path=trace_fifo_path,
                trace_summary_path=output_dir / "trace-summary.json",
                redacted_log_path=redacted_log_path,
                redaction_rules=redaction_rules,
                ready_timeout_secs=args.ready_timeout_secs,
                observation_secs=args.observation_secs,
                sigterm_timeout_secs=args.sigterm_timeout_secs,
                post_exit_settle_secs=args.post_exit_settle_secs,
                signal_guard=signal_guard,
            )
            summary["observer_lifecycle"] = lifecycle_report
            summary["observer_log"] = log_meta
            summary["trace"] = trace_summary
            worker_qual.write_json_atomic(output_dir / "trace-summary.json", trace_summary)
            summary["pass"] = True
            exit_code = 0
        except worker_qual.QualificationInterrupted as interrupted:
            summary["pass"] = False
            summary["interrupted"] = True
            summary["interrupted_signal"] = interrupted.signal_name
            summary["interrupted_signum"] = interrupted.signum
            summary["error"] = redact_text(
                f"{type(interrupted).__name__}: {interrupted}",
                redaction_rules,
            )
            print(f"observer qualification interrupted: {summary['error']}", file=sys.stderr)
            exit_code = 128 + interrupted.signum
        except RUNTIME_ERRORS as error:
            summary["pass"] = False
            summary["error"] = redact_text(
                f"{type(error).__name__}: {error}",
                redaction_rules,
            )
            print(f"observer qualification failed: {summary['error']}", file=sys.stderr)
            exit_code = 1
        finally:
            cleanup_errors: list[str] = []
            finally_interrupt: worker_qual.QualificationInterrupted | None = None
            if peer_server is not None:
                peer_port = peer_server.port
                try:
                    peer_snapshot = peer_server.snapshot()
                    summary["peer_traffic"] = {
                        "total_requests": peer_snapshot["total_requests"],
                        "permitted_get_count": peer_snapshot["permitted_get_count"],
                        "forbidden_request_count": peer_snapshot["forbidden_request_count"],
                        "overflowed": peer_snapshot["overflowed"],
                    }
                    worker_qual.write_json_atomic(output_dir / "peer-traffic.json", peer_snapshot)
                except worker_qual.QualificationInterrupted as interrupted:
                    finally_interrupt = interrupted
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"write peer-traffic.json failed: {err}")
                try:
                    peer_server.close()
                except worker_qual.QualificationInterrupted as interrupted:
                    if finally_interrupt is None:
                        finally_interrupt = interrupted
                    try:
                        peer_server.close()
                    except CLEANUP_FAILURES as err:
                        cleanup_errors.append(f"peer_server.close failed after interrupt: {err}")
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"peer_server.close failed: {err}")
                try:
                    worker_qual.verify_loopback_port_released(peer_port)
                except worker_qual.QualificationInterrupted as interrupted:
                    if finally_interrupt is None:
                        finally_interrupt = interrupted
                except CLEANUP_FAILURES as err:
                    cleanup_errors.append(f"peer loopback port cleanup check failed: {err}")
            if signal_guard.received_signal is not None or finally_interrupt is not None:
                interrupted_signum = (
                    signal_guard.received_signal
                    if signal_guard.received_signal is not None
                    else finally_interrupt.signum
                )
                interrupted_name = (
                    signal_guard.received_signal_name
                    if signal_guard.received_signal_name is not None
                    else (finally_interrupt.signal_name if finally_interrupt is not None else "SIGNAL")
                )
                summary["pass"] = False
                summary["interrupted"] = True
                summary.setdefault("interrupted_signal", interrupted_name)
                summary.setdefault("interrupted_signum", interrupted_signum)
                if exit_code == 0 and interrupted_signum is not None:
                    exit_code = 128 + interrupted_signum
            if cleanup_errors:
                summary["pass"] = False
                summary["cleanup_errors"] = [
                    redact_text(msg, redaction_rules) for msg in cleanup_errors
                ]
                print(
                    f"observer qualification cleanup failed: {'; '.join(summary['cleanup_errors'])}",
                    file=sys.stderr,
                )
                if exit_code == 0:
                    exit_code = 1
            summary["finished_utc"] = worker_qual.utc_now()
            summary["privacy"] = {
                "redacted_no_raw_traces_or_private_paths": True,
                "max_file_bytes": MAX_EVIDENCE_FILE_BYTES,
                "max_total_bytes": MAX_TOTAL_EVIDENCE_BYTES,
            }

            forbidden_secrets = (identity.secret_key_hex,) if identity is not None else ()
            identity_keyfile_paths = (
                (str(identity.keyfile_path),) if identity is not None else ()
            )
            forbidden_paths = tuple(
                dict.fromkeys(
                    (
                        str(private_dir),
                        str(isolated_home),
                        str(isolated_tmp),
                        str(data_dir),
                        str(observer_cwd),
                        str(trace_fifo_path),
                        str(model_source),
                        str(model_source.parent),
                        *identity_keyfile_paths,
                        *(path for path, _ in extra_private_paths),
                    )
                )
            )
            for _ in range(2):
                try:
                    worker_qual.write_json_atomic(output_dir / "summary.json", summary)
                    privacy_report = assert_evidence_privacy_and_bounds(
                        evidence_dir=output_dir,
                        forbidden_secrets=forbidden_secrets,
                        forbidden_paths=forbidden_paths,
                    )
                    summary["privacy"] = privacy_report
                    worker_qual.write_json_atomic(output_dir / "summary.json", summary)
                    assert_evidence_privacy_and_bounds(
                        evidence_dir=output_dir,
                        forbidden_secrets=forbidden_secrets,
                        forbidden_paths=forbidden_paths,
                    )
                    break
                except worker_qual.QualificationInterrupted as interrupted:
                    summary["pass"] = False
                    summary["interrupted"] = True
                    summary.setdefault("interrupted_signal", interrupted.signal_name)
                    summary.setdefault("interrupted_signum", interrupted.signum)
                    if exit_code == 0:
                        exit_code = 128 + interrupted.signum
                    continue
                except worker_qual.QualificationError as privacy_err:
                    redacted_privacy_error = redact_text(str(privacy_err), redaction_rules)
                    purge_evidence_directory(output_dir)
                    minimal_summary: dict[str, Any] = {
                        "schema": OBSERVER_QUALIFICATION_SCHEMA,
                        "started_utc": summary["started_utc"],
                        "finished_utc": summary["finished_utc"],
                        "pass": False,
                        "scope_note": OBSERVER_SCOPE_NOTE,
                        "candidate_commit": candidate_commit,
                        "candidate_version": expected_version,
                        "canonical_execution_profile": pins.canonical_execution_profile,
                        "inference_executed": False,
                        "privacy": {
                            "redacted_no_raw_traces_or_private_paths": False,
                            "purged_unsafe_artifacts": True,
                            "error": redacted_privacy_error,
                        },
                    }
                    worker_qual.write_json_atomic(output_dir / "summary.json", minimal_summary)
                    try:
                        assert_evidence_privacy_and_bounds(
                            evidence_dir=output_dir,
                            forbidden_secrets=forbidden_secrets,
                            forbidden_paths=forbidden_paths,
                        )
                    except worker_qual.QualificationError:
                        purge_evidence_directory(output_dir)
                    print(
                        f"observer qualification privacy gate failed: {redacted_privacy_error}",
                        file=sys.stderr,
                    )
                    exit_code = 1
                    break
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
