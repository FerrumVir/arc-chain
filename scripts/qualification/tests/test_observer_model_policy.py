import ast
import errno
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import signal
import sys
import tempfile
import threading
import tokenize
from types import SimpleNamespace
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[3]
OBSERVER_SOURCE = Path(__file__).resolve().parents[1] / "qualify_observer_model_policy.py"
WORKER_SOURCE = Path(__file__).resolve().parents[1] / "qualify_worker_startup.py"

WORKER_SPEC = importlib.util.spec_from_file_location("qualify_worker_startup", WORKER_SOURCE)
assert WORKER_SPEC is not None and WORKER_SPEC.loader is not None
WORKER_QUAL = importlib.util.module_from_spec(WORKER_SPEC)
sys.modules[WORKER_SPEC.name] = WORKER_QUAL
WORKER_SPEC.loader.exec_module(WORKER_QUAL)

OBSERVER_SPEC = importlib.util.spec_from_file_location(
    "qualify_observer_model_policy",
    OBSERVER_SOURCE,
)
assert OBSERVER_SPEC is not None and OBSERVER_SPEC.loader is not None
OBSERVER_QUAL = importlib.util.module_from_spec(OBSERVER_SPEC)
sys.modules[OBSERVER_SPEC.name] = OBSERVER_QUAL
OBSERVER_SPEC.loader.exec_module(OBSERVER_QUAL)

VALID_COMMIT = "a" * 40
VALID_BINARY_SHA = "b" * 64
VALID_ADDR = "11" * 32
VALID_PUB = "22" * 32
VALID_SECRET = "fe" * 32


def write_synthetic_repo(root: Path, overrides: dict[str, object] | None = None) -> None:
    cfg = overrides or {}
    (root / "docs" / "protocol" / "packages").mkdir(parents=True, exist_ok=True)
    (root / "crates" / "arc-legacy-bridge" / "pins").mkdir(parents=True, exist_ok=True)

    version = str(cfg.get("version", "0.8.29"))
    (root / "Cargo.toml").write_text(
        f'[workspace]\nmembers = []\n\n[workspace.package]\nversion = "{version}"\n',
        encoding="utf-8",
    )

    manifest_bytes = int(cfg.get("manifest_bytes", 128))
    pin_size = int(cfg.get("pin_size", manifest_bytes))
    manifest_sha256 = str(cfg.get("manifest_sha256", "11" * 32))
    pin_sha256 = str(cfg.get("pin_sha256", manifest_sha256))
    manifest_blake3 = str(cfg.get("manifest_blake3", "22" * 32))
    file_name = str(cfg.get("file_name", "llama-2-7b-chat.Q4_K_M.gguf"))
    model_url = str(cfg.get("model_url", f"https://example.invalid/models/{file_name}"))

    (root / "docs" / "protocol" / "packages" / "llama-2-7b-q4km.manifest.json").write_text(
        json.dumps(
            {
                "artifact": {
                    "bytes": manifest_bytes,
                    "sha256": manifest_sha256,
                    "blake3": manifest_blake3,
                }
            }
        ),
        encoding="utf-8",
    )

    origins = list(
        cfg.get(
            "origins",
            [
                "https://198.51.100.1",
                "https://198.51.100.2",
                "https://198.51.100.3",
                "https://198.51.100.4",
                "https://198.51.100.5",
                "https://198.51.100.6",
            ],
        )
    )
    (root / "crates" / "arc-legacy-bridge" / "pins" / "active.json").write_text(
        json.dumps(
            {
                "community_rpc_origins": origins,
                "model": {
                    "file_name": file_name,
                    "size": pin_size,
                    "sha256": pin_sha256,
                    "url": model_url,
                },
            }
        ),
        encoding="utf-8",
    )
    (root / "genesis.toml").write_text(
        str(cfg.get("genesis", '[chain]\nname = "arc-testnet"\n')),
        encoding="utf-8",
    )
    (root / "testnet-seeds.txt").write_text(
        str(
            cfg.get(
                "seeds",
                "\n".join(f"198.51.100.{idx}:9091" for idx in range(1, 7)) + "\n",
            )
        ),
        encoding="utf-8",
    )
    if "main_rs" in cfg:
        main_rs_path = root / "crates" / "arc-node" / "src" / "main.rs"
        main_rs_path.parent.mkdir(parents=True, exist_ok=True)
        main_rs_path.write_text(str(cfg["main_rs"]), encoding="utf-8")


def make_pins_for_bytes(model_bytes: bytes, version: str = "0.8.29") -> object:
    return WORKER_QUAL.RepoPins(
        candidate_version=version,
        model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
        model_size=len(model_bytes),
        model_sha256=hashlib.sha256(model_bytes).hexdigest(),
        model_blake3="33" * 32,
        model_url="https://example.invalid/models/llama-2-7b-chat.Q4_K_M.gguf",
        production_ipv4s=tuple(f"198.51.100.{idx}" for idx in range(1, 7)),
        canonical_execution_profile=WORKER_QUAL.CANONICAL_EXECUTION_PROFILE,
    )


def make_http_result(status: int, headers: dict[str, str], body: object) -> object:
    raw = json.dumps(body).encode("utf-8") if body is not None else b""
    lowered = {key.lower(): value for key, value in headers.items()}
    return WORKER_QUAL.HttpResult(status=status, headers=lowered, raw_body=raw, json_body=body)


def valid_observer_health_body(
    version: str = "0.8.29",
    binary_sha256: str | None = VALID_BINARY_SHA,
) -> dict[str, object]:
    return {
        "status": "degraded",
        "version": version,
        "height": 0,
        "peers": 0,
        "chain_participation_enabled": False,
        "degraded_reason": "block liveness unknown",
        "startup_phase": None,
        "binary_sha256": binary_sha256,
        "features": ["candle"],
    }


def valid_observer_readiness_body() -> dict[str, object]:
    return {
        "schema": "arc.inference.readiness.v1",
        "safe_to_dispatch": False,
        "community_dispatch_ready": False,
        "local_model_ready": False,
        "sharded_pipeline_ready": False,
        "live_community_workers": 0,
        "model_id": None,
        "required_community_execution_profile": WORKER_QUAL.CANONICAL_EXECUTION_PROFILE,
        "mutation_free_observation": True,
    }


def make_fake_proc_entry(
    proc_root: Path,
    pid: int,
    comm: str,
    state: str,
    ppid: int,
    pgid: int,
    starttime: int,
    exe_target: Path | None,
    fd_targets: dict[int, Path | str] | None = None,
    maps_text: str | None = None,
) -> None:
    entry = proc_root / str(pid)
    entry.mkdir(parents=True, exist_ok=True)
    trailing = [str(0)] * 16 + [str(starttime)] + [str(0)] * 5
    stat_line = f"{pid} ({comm}) {state} {ppid} {pgid} " + " ".join(trailing) + "\n"
    (entry / "stat").write_text(stat_line, encoding="utf-8")
    exe_link = entry / "exe"
    if exe_link.exists() or exe_link.is_symlink():
        exe_link.unlink()
    if exe_target is not None:
        exe_link.symlink_to(exe_target)
    fd_dir = entry / "fd"
    fd_dir.mkdir(exist_ok=True)
    for existing in list(fd_dir.iterdir()):
        existing.unlink()
    if fd_targets:
        for fd_num, target in fd_targets.items():
            (fd_dir / str(fd_num)).symlink_to(target)
    if maps_text is not None:
        (entry / "maps").write_text(maps_text, encoding="utf-8")


def write_fake_fdinfo(proc_root: Path, pidfd: int, target_pid: int) -> None:
    fdinfo_dir = proc_root / "self" / "fdinfo"
    fdinfo_dir.mkdir(parents=True, exist_ok=True)
    (fdinfo_dir / str(pidfd)).write_text(
        f"pos:\t0\nflags:\t02000002\nPid:\t{target_pid}\nNSpid:\t{target_pid}\n",
        encoding="utf-8",
    )


def make_analyzer_fixture(tmp_root: Path) -> tuple[object, Path, Path, Path, Path, Path]:
    node_bin = tmp_root / "bin" / "arc-node"
    node_bin.parent.mkdir(parents=True, exist_ok=True)
    node_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    os.chmod(node_bin, 0o755)
    isolated_home = tmp_root / "private" / "home"
    (isolated_home / ".arc-models").mkdir(parents=True, exist_ok=True)
    staged_model = isolated_home / ".arc-models" / "llama2-7b.gguf"
    staged_model.write_bytes(b"fixture-gguf-payload")
    source_dir = tmp_root / "model-src"
    source_dir.mkdir(parents=True, exist_ok=True)
    source_model = source_dir / "llama-2-7b-chat.Q4_K_M.gguf"
    source_model.write_bytes(b"fixture-gguf-payload")
    observer_cwd = tmp_root / "private" / "cwd"
    observer_cwd.mkdir(parents=True, exist_ok=True)
    analyzer = OBSERVER_QUAL.ObserverTraceAnalyzer(
        expected_node_binary=node_bin,
        isolated_home=isolated_home,
        staged_model_path=staged_model,
        source_model_path=source_model,
        model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
        observer_cwd=observer_cwd,
    )
    return analyzer, node_bin, isolated_home, staged_model, source_model, observer_cwd


def build_clean_trace_lines(node_bin: Path, node_pid: int, data_dir: Path) -> list[str]:
    return [
        f'execve("{node_bin.resolve()}", ["{node_bin.resolve()}", "--no-community", "--no-model-autodiscovery"], 0x7fff /* 10 vars */) = 0',
        'openat(AT_FDCWD, "/etc/ld.so.cache", O_RDONLY|O_CLOEXEC) = 3</etc/ld.so.cache>',
        "strace: Process 2002 attached",
        f'[pid {node_pid}] openat(AT_FDCWD, "{data_dir}/state.wal", O_RDWR|O_CREAT, 0600) = 4<{data_dir}/state.wal>',
        f'[pid {node_pid}] newfstatat(AT_FDCWD, "{data_dir}/state.wal", {{st_mode=S_IFREG|0600, st_size=4096, ...}}, 0) = 0',
        '[pid 2002] openat(AT_FDCWD, "/etc/hosts", O_RDONLY <unfinished ...>',
        '[pid 2002] <... openat resumed>) = 5</etc/hosts>',
        f"[pid {node_pid}] --- SIGRTMIN+1 {{si_signo=SIGRTMIN+1, si_code=SI_TKILL}} ---",
        f"[pid {node_pid}] --- SIGTERM {{si_signo=SIGTERM, si_code=SI_USER}} ---",
        "[pid 2003] +++ exited with 0 +++",
        "[pid 2002] +++ exited with 0 +++",
        "+++ exited with 0 +++",
    ]


def summarize_lines(analyzer: object, lines: list[str], **overrides: object) -> dict[str, object]:
    raw_bytes = ("\n".join(lines) + ("\n" if lines else "")).encode("utf-8")
    for line in lines:
        analyzer.ingest_line(line)
    kwargs: dict[str, object] = {
        "total_bytes": len(raw_bytes),
        "stream_eof": True,
        "overflowed": False,
        "overflow_reason": None,
        "writer_connected": True,
        "trace_sha256": hashlib.sha256(raw_bytes).hexdigest(),
    }
    kwargs.update(overrides)
    return analyzer.summarize(**kwargs)


def write_keyfile(path: Path, secret_hex: str = VALID_SECRET) -> None:
    path.write_text(
        json.dumps(
            {
                "scheme": "ed25519",
                "address": VALID_ADDR,
                "public_key": VALID_PUB,
                "secret_key": secret_hex,
            }
        ),
        encoding="utf-8",
    )
    os.chmod(path, 0o600)


class ObserverModelPolicyQualificationTests(unittest.TestCase):
    def test_pins_commit_version_and_source_literals(self) -> None:
        pins = WORKER_QUAL.load_repo_pins(REPO_ROOT)
        OBSERVER_QUAL.validate_observer_source_literals(REPO_ROOT)
        self.assertEqual(OBSERVER_QUAL.validate_candidate_commit(VALID_COMMIT), VALID_COMMIT)
        self.assertEqual(
            OBSERVER_QUAL.validate_expected_version(None, pins),
            pins.candidate_version,
        )
        self.assertEqual(
            OBSERVER_QUAL.validate_expected_version(pins.candidate_version, pins),
            pins.candidate_version,
        )

        for bad_commit in (None, "", "deadbeef", "A" * 40, "g" * 40, "a" * 39, "a" * 41):
            with self.subTest(bad_commit=bad_commit):
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "candidate-commit"):
                    OBSERVER_QUAL.validate_candidate_commit(bad_commit)

        for bad_version in ("not-a-semver", "0.0.1"):
            with self.subTest(bad_version=bad_version):
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "expected-version"):
                    OBSERVER_QUAL.validate_expected_version(bad_version, pins)

        with tempfile.TemporaryDirectory() as tmp:
            repo_missing = Path(tmp) / "repo-missing"
            write_synthetic_repo(repo_missing)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "does not exist"):
                OBSERVER_QUAL.validate_observer_source_literals(repo_missing)

            repo_symlink = Path(tmp) / "repo-symlink"
            write_synthetic_repo(repo_symlink)
            real_target = Path(tmp) / "real-main.rs"
            real_target.write_text("\n".join(OBSERVER_QUAL.OBSERVER_REQUIRED_LOG_MARKERS) + "\n", encoding="utf-8")
            sym_main = repo_symlink / "crates" / "arc-node" / "src" / "main.rs"
            sym_main.parent.mkdir(parents=True, exist_ok=True)
            sym_main.symlink_to(real_target)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "must not be a symlink"):
                OBSERVER_QUAL.validate_observer_source_literals(repo_symlink)

            repo = Path(tmp) / "repo"
            write_synthetic_repo(repo, {"main_rs": "fn main() {}\n"})
            with self.assertRaisesRegex(
                WORKER_QUAL.QualificationError,
                "missing bound observer log literal",
            ):
                OBSERVER_QUAL.validate_observer_source_literals(repo)

    def test_cli_and_strace_command_guards(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            node_bin = root / "arc-node"
            node_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            strace_bin = root / "strace"
            strace_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

            cmd = OBSERVER_QUAL.build_observer_command(
                node_binary=node_bin,
                rpc_port=18180,
                data_dir=root / "data",
                genesis_path=root / "genesis.toml",
                keyfile_path=root / "id.json",
                peer_url="http://127.0.0.1:18190",
            )
            self.assertIn("--no-community", cmd)
            self.assertIn("--no-model-autodiscovery", cmd)
            self.assertEqual(cmd[cmd.index("--stake") + 1], "0")
            self.assertEqual(cmd[cmd.index("--min-stake") + 1], "0")
            self.assertEqual(cmd[cmd.index("--p2p-port") + 1], "0")
            self.assertEqual(cmd[cmd.index("--community-rpc-url") + 1], "http://127.0.0.1:18190")
            for forbidden in OBSERVER_QUAL.FORBIDDEN_OBSERVER_CLI_FLAGS:
                self.assertNotIn(forbidden, cmd)

            for bad_peer in (
                "https://127.0.0.1:18190",
                "http://localhost:18190",
                "http://198.51.100.1:8545",
                "http://127.0.0.1",
            ):
                with self.subTest(bad_peer=bad_peer):
                    with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "loopback peer URL"):
                        OBSERVER_QUAL.build_observer_command(
                            node_binary=node_bin,
                            rpc_port=18180,
                            data_dir=root / "data",
                            genesis_path=root / "genesis.toml",
                            keyfile_path=root / "id.json",
                            peer_url=bad_peer,
                        )

            strace_cmd = OBSERVER_QUAL.build_strace_command(
                strace_binary=strace_bin,
                trace_output_path=root / "trace.fifo",
                observer_cmd=cmd,
            )
            sep_idx = strace_cmd.index("--")
            strace_flags = strace_cmd[:sep_idx]
            self.assertIn("-f", strace_flags)
            self.assertIn("-y", strace_flags)
            self.assertIn("trace=%file", strace_flags)
            self.assertNotIn("-D", strace_flags)
            self.assertNotIn("--daemonize", strace_flags)
            self.assertNotIn("-qq", strace_flags)
            self.assertEqual(strace_cmd[sep_idx + 1 :], cmd)

    def test_stage_verified_default_model_hardlink_copy_fallback_and_identity_guards(self) -> None:
        model_bytes = b"GGUF-deterministic-observer-qualification-fixture" * 16
        pins = make_pins_for_bytes(model_bytes)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            model_dir = root / "model-src"
            model_dir.mkdir()
            source_model = model_dir / "llama-2-7b-chat.Q4_K_M.gguf"
            source_model.write_bytes(model_bytes)

            home_hardlink = root / "home-hardlink"
            home_hardlink.mkdir(mode=0o700)
            fixture = OBSERVER_QUAL.stage_verified_default_model(source_model, home_hardlink, pins)
            self.assertEqual(fixture.materialization, "hardlink")
            self.assertEqual((fixture.staged_dev, fixture.staged_ino), (fixture.source_dev, fixture.source_ino))
            self.assertEqual(fixture.staged_path, home_hardlink / ".arc-models" / "llama2-7b.gguf")
            redacted = fixture.to_redacted_dict()
            self.assertEqual(redacted["staged_location"], "<isolated_home>/.arc-models/llama2-7b.gguf")
            self.assertNotIn(str(root), json.dumps(redacted))
            OBSERVER_QUAL.verify_staged_model_intact(fixture, pins)

            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "existing staged"):
                OBSERVER_QUAL.stage_verified_default_model(source_model, home_hardlink, pins)

            home_copy = root / "home-copy"
            home_copy.mkdir(mode=0o700)
            with mock.patch.object(
                OBSERVER_QUAL.os,
                "link",
                side_effect=OSError(errno.EXDEV, "cross-device link"),
            ):
                copied = OBSERVER_QUAL.stage_verified_default_model(source_model, home_copy, pins)
            self.assertEqual(copied.materialization, "copy")
            self.assertFalse(copied.to_redacted_dict()["inode_matches_source"])
            OBSERVER_QUAL.verify_staged_model_intact(copied, pins)

            copied.staged_path.write_bytes(b"X" + model_bytes[1:])
            with self.assertRaisesRegex(
                WORKER_QUAL.QualificationError,
                "timestamps changed|sha256 changed|inode changed",
            ):
                OBSERVER_QUAL.verify_staged_model_intact(copied, pins)

            home_hardlink_mutate = root / "home-hardlink-mutate"
            home_hardlink_mutate.mkdir(mode=0o700)
            mutated_source = model_dir / "mutable-source.gguf"
            mutated_source.write_bytes(model_bytes)
            hl_mutate = OBSERVER_QUAL.stage_verified_default_model(
                mutated_source,
                home_hardlink_mutate,
                pins,
            )
            orig_mtime_ns = hl_mutate.staged_mtime_ns
            os.utime(hl_mutate.staged_path, ns=(orig_mtime_ns, orig_mtime_ns + 1_000_000))
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "timestamps changed"):
                OBSERVER_QUAL.verify_staged_model_intact(hl_mutate, pins)

            with hl_mutate.staged_path.open("r+b") as handle:
                handle.seek(0)
                handle.write(b"Q")
            new_stat = os.lstat(hl_mutate.staged_path)
            spoofed_timestamps_fixture = OBSERVER_QUAL.StagedModelFixture(
                staged_path=hl_mutate.staged_path,
                source_path=hl_mutate.source_path,
                materialization="hardlink",
                bytes_size=hl_mutate.bytes_size,
                sha256=hl_mutate.sha256,
                expected_blake3=hl_mutate.expected_blake3,
                source_dev=hl_mutate.source_dev,
                source_ino=hl_mutate.source_ino,
                staged_dev=hl_mutate.staged_dev,
                staged_ino=hl_mutate.staged_ino,
                staged_mtime_ns=new_stat.st_mtime_ns,
                staged_ctime_ns=new_stat.st_ctime_ns,
            )
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "sha256 changed"):
                OBSERVER_QUAL.verify_staged_model_intact(spoofed_timestamps_fixture, pins)

            replacement = root / "replacement.gguf"
            replacement.write_bytes(model_bytes)
            fixture.staged_path.unlink()
            os.link(replacement, fixture.staged_path)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "inode changed"):
                OBSERVER_QUAL.verify_staged_model_intact(fixture, pins)

            bad_size_model = model_dir / "wrong-size.gguf"
            bad_size_model.write_bytes(model_bytes[:-1])
            home_bad = root / "home-bad"
            home_bad.mkdir(mode=0o700)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "size mismatch"):
                OBSERVER_QUAL.stage_verified_default_model(bad_size_model, home_bad, pins)

            bad_sha_model = model_dir / "wrong-sha.gguf"
            bad_sha_model.write_bytes(b"Z" + model_bytes[1:])
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "sha256 mismatch"):
                OBSERVER_QUAL.stage_verified_default_model(bad_sha_model, home_bad, pins)

            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "does not exist"):
                OBSERVER_QUAL.stage_verified_default_model(model_dir / "missing.gguf", home_bad, pins)

            symlink_model = model_dir / "symlink.gguf"
            symlink_model.symlink_to(source_model)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "must not be a symlink"):
                OBSERVER_QUAL.stage_verified_default_model(symlink_model, home_bad, pins)

            out_dir = root / "out"
            priv_dir = root / "priv"
            out_dir.mkdir()
            priv_dir.mkdir()
            OBSERVER_QUAL.ensure_disjoint_directories(out_dir, priv_dir, model_dir)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "strictly disjoint"):
                OBSERVER_QUAL.ensure_disjoint_directories(priv_dir / "nested-out", priv_dir, model_dir)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "strictly disjoint"):
                OBSERVER_QUAL.ensure_disjoint_directories(out_dir, model_dir, model_dir)

    def test_file_output_pid_prefix_preserves_trace_completeness_and_access_checks(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fixture = make_analyzer_fixture(root)
            _, node_bin, _, staged_model, _, _ = fixture
            lines = [
                f'2001  execve("{node_bin.resolve()}", ["{node_bin.resolve()}"], 0x7fff) = 0',
                '2001  openat(AT_FDCWD, "/etc/ld.so.cache", O_RDONLY) = 3</etc/ld.so.cache>',
                '2002  openat(AT_FDCWD, "/etc/hosts", O_RDONLY <unfinished ...>',
                '2002  <... openat resumed>) = 5</etc/hosts>',
                '2001  --- SIGTERM {si_signo=SIGTERM, si_code=SI_USER} ---',
                '2002  +++ exited with 0 +++',
                '2001  +++ exited with 0 +++',
            ]
            cases = (
                ("clean", lines, None),
                ("missing_exit", lines[:-1], "missing exit marker"),
                (
                    "model_access",
                    lines[:4]
                    + [f'2001  openat(AT_FDCWD, "{staged_model}", O_RDONLY) = 6<{staged_model}>']
                    + lines[4:],
                    "model",
                ),
                ("malformed_prefix", [lines[0].replace("2001  ", "2001bad ")] + lines[1:], "malformed"),
                ("zero_pid", [lines[0].replace("2001  ", "0  ")] + lines[1:], "malformed"),
            )
            for name, records, expected_error in cases:
                with self.subTest(name=name):
                    analyzer = make_analyzer_fixture(root)[0]
                    summary = summarize_lines(analyzer, records)
                    args = dict(
                        trace_summary=summary,
                        analyzer=analyzer,
                        verified_node_pid=2001,
                        strace_exit_code=0,
                        forced_kill=False,
                    )
                    if expected_error is not None:
                        with self.assertRaisesRegex(WORKER_QUAL.QualificationError, expected_error):
                            OBSERVER_QUAL.validate_trace_completeness_and_zero_access(**args)
                    else:
                        OBSERVER_QUAL.validate_trace_completeness_and_zero_access(**args)
                        self.assertEqual(summary["syscall_lines"], 3)
                        self.assertEqual(summary["unfinished_opened_count"], 1)
                        self.assertEqual(summary["unfinished_resumed_count"], 1)
                        self.assertEqual(summary["unclosed_pid_count"], 0)
                        self.assertEqual(analyzer.pid_exit_codes, {2001: 0, 2002: 0})

    def test_trace_analyzer_detects_every_model_access_vector_and_passes_clean_trace(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            analyzer, node_bin, isolated_home, staged_model, source_model, observer_cwd = (
                make_analyzer_fixture(root)
            )
            data_dir = root / "private" / "data"
            clean_lines = build_clean_trace_lines(node_bin, 2001, data_dir)
            clean_summary = summarize_lines(analyzer, clean_lines)
            OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                trace_summary=clean_summary,
                analyzer=analyzer,
                verified_node_pid=2001,
                strace_exit_code=0,
                forced_kill=False,
            )
            self.assertEqual(clean_summary["model_access_count"], 0)
            self.assertEqual(clean_summary["malformed_line_count"], 0)
            self.assertEqual(clean_summary["pending_unfinished_count"], 0)
            self.assertEqual(clean_summary["unfinished_mismatch_count"], 0)
            self.assertEqual(clean_summary["ambiguous_unprefixed_event_count"], 0)
            self.assertEqual(clean_summary["unclosed_pid_count"], 0)
            self.assertEqual(clean_summary["unfinished_opened_count"], 1)
            self.assertEqual(clean_summary["unfinished_resumed_count"], 1)
            self.assertEqual(analyzer.pid_exit_codes.get(2001), 0)
            self.assertTrue(clean_summary["sigterm_observed"])

            transition_valid_cases = (
                (
                    "worker_tid_exits_last_unprefixed",
                    [
                        f'execve("{node_bin.resolve()}", ["{node_bin.resolve()}"], 0x7fff) = 0',
                        f'[pid 2001] openat(AT_FDCWD, "{data_dir}/state.wal", O_RDWR) = 4<{data_dir}/state.wal>',
                        '[pid 2002] openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 5</etc/hosts>',
                        "[pid 2001] --- SIGTERM {si_signo=SIGTERM, si_code=SI_USER} ---",
                        "[pid 2001] +++ exited with 0 +++",
                        "+++ exited with 0 +++",
                    ],
                ),
                (
                    "root_never_prefixed_worker_closes_then_root_unprefixed_exit",
                    [
                        f'execve("{node_bin.resolve()}", ["{node_bin.resolve()}"], 0x7fff) = 0',
                        '[pid 2002] openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 5</etc/hosts>',
                        "--- SIGTERM {si_signo=SIGTERM, si_code=SI_USER} ---",
                        "[pid 2002] +++ exited with 0 +++",
                        "+++ exited with 0 +++",
                    ],
                ),
                (
                    "unfinished_crosses_nprocs_drop_to_one_and_rise_from_one",
                    [
                        f'execve("{node_bin.resolve()}", ["{node_bin.resolve()}"], 0x7fff) = 0',
                        'openat(AT_FDCWD, "/etc/ld.so.cache", O_RDONLY <unfinished ...>',
                        '[pid 2001] <... openat resumed>) = 3</etc/ld.so.cache>',
                        '[pid 2002] openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 4</etc/hosts>',
                        '[pid 2001] openat(AT_FDCWD, "/etc/resolv.conf", O_RDONLY <unfinished ...>',
                        "[pid 2002] +++ exited with 0 +++",
                        '<... openat resumed>) = 5</etc/resolv.conf>',
                        "--- SIGTERM {si_signo=SIGTERM, si_code=SI_USER} ---",
                        "+++ exited with 0 +++",
                    ],
                ),
            )
            for label, trace_lines in transition_valid_cases:
                with self.subTest(transition_valid=label):
                    tr_analyzer = OBSERVER_QUAL.ObserverTraceAnalyzer(
                        expected_node_binary=node_bin,
                        isolated_home=isolated_home,
                        staged_model_path=staged_model,
                        source_model_path=source_model,
                        model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                        observer_cwd=observer_cwd,
                    )
                    tr_summary = summarize_lines(tr_analyzer, trace_lines)
                    OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                        trace_summary=tr_summary,
                        analyzer=tr_analyzer,
                        verified_node_pid=2001,
                        strace_exit_code=0,
                        forced_kill=False,
                    )

            model_touch_cases = (
                (
                    "staged_default_openat",
                    [f'[pid 2001] openat(AT_FDCWD, "{staged_model}", O_RDONLY) = 7<{staged_model}>'],
                    "default_model_file",
                ),
                (
                    "arc_models_dir_statx",
                    [f'[pid 2001] statx(AT_FDCWD, "{isolated_home}/.arc-models", AT_STATX_SYNC_AS_STAT, STATX_ALL, {{stx_mask=STATX_BASIC_STATS, ...}}) = 0'],
                    "arc_models_dir",
                ),
                (
                    "cwd_relative_llama2",
                    ['[pid 2001] newfstatat(AT_FDCWD, "./llama2-7b.gguf", 0x7fff, 0) = -1 ENOENT (No such file or directory)'],
                    "default_discovery_candidate",
                ),
                (
                    "cwd_relative_q4km",
                    [f'[pid 2001] openat(AT_FDCWD, "{observer_cwd}/llama-2-7b.Q4_K_M.gguf", O_RDONLY) = -1 ENOENT'],
                    "default_discovery_candidate",
                ),
                (
                    "opt_arc_default",
                    ['[pid 2001] statx(AT_FDCWD, "/opt/arc/llama2-7b.gguf", 0, STATX_BASIC_STATS, 0x7fff) = -1 ENOENT'],
                    "default_discovery_candidate",
                ),
                (
                    "var_lib_arc_default",
                    ['[pid 2001] access("/var/lib/arc/llama2-7b.gguf", R_OK) = -1 ENOENT'],
                    "default_discovery_candidate",
                ),
                (
                    "source_model_artifact",
                    [f'[pid 2001] openat(AT_FDCWD, "{source_model}", O_RDONLY) = 8<{source_model}>'],
                    "source_model_artifact",
                ),
                (
                    "arbitrary_gguf_extension",
                    ['[pid 2001] openat(AT_FDCWD, "/tmp/unexpected-weights.gguf", O_RDONLY) = -1 ENOENT'],
                    "gguf_or_int8_extension",
                ),
                (
                    "arbitrary_arc_int8_extension",
                    ['[pid 2001] openat(AT_FDCWD, "/tmp/cached.arc-int8", O_RDONLY) = -1 ENOENT'],
                    "gguf_or_int8_extension",
                ),
                (
                    "decoded_fd_y_deleted_path",
                    [f'[pid 2001] newfstatat(8<{staged_model} (deleted)>, "", 0x7fff, AT_EMPTY_PATH) = 0'],
                    "default_model_file",
                ),
                (
                    "paired_unfinished_resumed_model_fd",
                    [
                        '[pid 2001] openat(AT_FDCWD, "/dev/null", O_RDONLY <unfinished ...>',
                        f'[pid 2001] <... openat resumed>) = 9<{staged_model}>',
                    ],
                    "default_model_file",
                ),
            )
            for label, extra_lines, expected_category in model_touch_cases:
                with self.subTest(case=label):
                    case_analyzer = OBSERVER_QUAL.ObserverTraceAnalyzer(
                        expected_node_binary=node_bin,
                        isolated_home=isolated_home,
                        staged_model_path=staged_model,
                        source_model_path=source_model,
                        model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                        observer_cwd=observer_cwd,
                    )
                    lines = build_clean_trace_lines(node_bin, 2001, data_dir)
                    for offset, extra_line in enumerate(extra_lines):
                        lines.insert(3 + offset, extra_line)
                    summary = summarize_lines(case_analyzer, lines)
                    self.assertGreaterEqual(summary["model_access_count"], 1)
                    self.assertIn(expected_category, summary["model_access_by_category"])
                    with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "touched model path"):
                        OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                            trace_summary=summary,
                            analyzer=case_analyzer,
                            verified_node_pid=2001,
                            strace_exit_code=0,
                            forced_kill=False,
                        )

    def test_trace_completeness_rejects_missing_malformed_truncated_incomplete_unfinished_and_unclosed(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _, node_bin, isolated_home, staged_model, source_model, observer_cwd = (
                make_analyzer_fixture(root)
            )
            data_dir = root / "private" / "data"

            cases: list[tuple[str, str, object]] = [
                ("forced_kill", "forced-kill", lambda lines: (lines, {"forced_kill": True})),
                ("nonzero_strace_rc", "non-zero status", lambda lines: (lines, {"strace_exit_code": 1})),
                (
                    "overflowed_trace",
                    "overflowed",
                    lambda lines: (lines, {"summary_overrides": {"overflowed": True, "overflow_reason": "trace overflowed"}}),
                ),
                (
                    "writer_not_connected",
                    "incomplete strace stream",
                    lambda lines: (lines, {"summary_overrides": {"writer_connected": False}}),
                ),
                (
                    "missing_stream_eof",
                    "incomplete strace stream",
                    lambda lines: (lines, {"summary_overrides": {"stream_eof": False}}),
                ),
                ("empty_trace", "empty strace trace", lambda lines: ([], {})),
                (
                    "malformed_garbage_line",
                    "malformed/unparseable",
                    lambda lines: (lines[:2] + ["unrecognized trace line ???"] + lines[2:], {}),
                ),
                (
                    "malformed_truncated_mid_syscall",
                    "malformed/unparseable",
                    lambda lines: (lines[:2] + ['[pid 2001] openat(AT_FDCWD, "/etc/hosts'] + lines[2:], {}),
                ),
                (
                    "malformed_bad_return_syntax",
                    "malformed/unparseable",
                    lambda lines: (lines[:2] + ['[pid 2001] openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = nope'] + lines[2:], {}),
                ),
                (
                    "malformed_signal_line",
                    "malformed/unparseable",
                    lambda lines: (lines[:2] + ["--- not a real signal"] + lines[2:], {}),
                ),
                (
                    "malformed_resumed_line",
                    "malformed/unparseable",
                    lambda lines: (
                        lines[:2]
                        + [
                            '[pid 2001] openat(AT_FDCWD, "/etc/hosts", O_RDONLY <unfinished ...>',
                            "[pid 2001] <... openat resumed> missing-equals",
                        ]
                        + lines[2:],
                        {},
                    ),
                ),
                (
                    "truncated_quoted_path_string",
                    "truncated path string",
                    lambda lines: (
                        lines[:2]
                        + ['[pid 2001] openat(AT_FDCWD, "/very/long/path/prefix"..., O_RDONLY) = 6']
                        + lines[2:],
                        {},
                    ),
                ),
                (
                    "unresumed_unfinished_syscall",
                    "unfinished syscall",
                    lambda lines: (
                        lines[:2]
                        + ['[pid 2001] openat(AT_FDCWD, "/etc/hosts", O_RDONLY <unfinished ...>']
                        + lines[2:],
                        {},
                    ),
                ),
                (
                    "orphan_resumed_without_unfinished",
                    "mismatched unfinished/resumed",
                    lambda lines: (
                        lines[:2]
                        + ['[pid 2001] <... openat resumed>) = 6</etc/hosts>']
                        + lines[2:],
                        {},
                    ),
                ),
                (
                    "mismatched_unfinished_resumed_syscall_name",
                    "mismatched unfinished/resumed",
                    lambda lines: (
                        lines[:2]
                        + [
                            '[pid 2001] openat(AT_FDCWD, "/etc/hosts", O_RDONLY <unfinished ...>',
                            '[pid 2001] <... statx resumed>) = 0',
                        ]
                        + lines[2:],
                        {},
                    ),
                ),
                (
                    "unclosed_attached_thread",
                    "missing exit marker",
                    lambda lines: (
                        lines[:2]
                        + [
                            "strace: Process 2009 attached",
                            '[pid 2009] openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 6</etc/hosts>',
                        ]
                        + lines[2:-1]
                        + ["[pid 2001] +++ exited with 0 +++"],
                        {},
                    ),
                ),
                (
                    "missing_target_execve",
                    "did not record execve",
                    lambda lines: (lines[1:], {}),
                ),
                (
                    "unexpected_curl_execve",
                    "unexpectedly executed child",
                    lambda lines: (
                        lines[:2] + ['[pid 2002] execve("/usr/bin/curl", ["curl", "-sLf"], 0x7fff) = 0'] + lines[2:],
                        {},
                    ),
                ),
                (
                    "unexpected_curl_execveat",
                    "unexpectedly executed child",
                    lambda lines: (
                        lines[:2] + ['[pid 2002] execveat(AT_FDCWD, "/usr/bin/curl", ["curl"], 0x7fff, 0) = 0'] + lines[2:],
                        {},
                    ),
                ),
                (
                    "detached_mid_run",
                    "detached mid-run",
                    lambda lines: (lines[:-1] + ["strace: Process 2001 detached"], {}),
                ),
                (
                    "strace_diagnostic_error",
                    "diagnostic error line",
                    lambda lines: (
                        lines[:2] + ["strace: ptrace(PTRACE_SYSCALL): Operation not permitted"] + lines[2:],
                        {},
                    ),
                ),
                (
                    "killed_by_sigkill",
                    "killed by signal",
                    lambda lines: (lines[:-1] + ["[pid 2001] +++ killed by SIGKILL +++"], {}),
                ),
                (
                    "nonzero_traced_exit",
                    "non-zero exit status",
                    lambda lines: (lines[:-1] + ["[pid 2001] +++ exited with 1 +++"], {}),
                ),
                (
                    "missing_verified_root_exit",
                    "missing exit marker|missing clean exit code 0",
                    lambda lines: (lines[:-1], {}),
                ),
                (
                    "unprefixed_exit_with_two_live_pids",
                    "ambiguous unprefixed",
                    lambda lines: (lines[:-2] + ["+++ exited with 0 +++"], {}),
                ),
                (
                    "unprefixed_unfinished_with_two_live_pids",
                    "ambiguous unprefixed|mismatched unfinished",
                    lambda lines: (
                        lines[:5]
                        + ['openat(AT_FDCWD, "/etc/hosts", O_RDONLY <unfinished ...>']
                        + lines[5:],
                        {},
                    ),
                ),
                (
                    "two_unprefixed_exits",
                    "unprefixed exit markers",
                    lambda lines: (lines + ["+++ exited with 0 +++"], {}),
                ),
                (
                    "missing_sigterm_delivery",
                    "did not record SIGTERM",
                    lambda lines: ([line for line in lines if "SIGTERM" not in line], {}),
                ),
                (
                    "fifo_read_error",
                    "read error",
                    lambda lines: (lines, {"summary_overrides": {"read_error": "simulated EIO"}}),
                ),
            ]
            for name, pattern, mutator in cases:
                with self.subTest(case=name):
                    analyzer = OBSERVER_QUAL.ObserverTraceAnalyzer(
                        expected_node_binary=node_bin,
                        isolated_home=isolated_home,
                        staged_model_path=staged_model,
                        source_model_path=source_model,
                        model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                        observer_cwd=observer_cwd,
                    )
                    base_lines = build_clean_trace_lines(node_bin, 2001, data_dir)
                    mutated_lines, opts = mutator(base_lines)
                    summary = summarize_lines(
                        analyzer,
                        mutated_lines,
                        **opts.get("summary_overrides", {}),
                    )
                    with self.assertRaisesRegex(WORKER_QUAL.QualificationError, pattern):
                        OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                            trace_summary=summary,
                            analyzer=analyzer,
                            verified_node_pid=2001,
                            strace_exit_code=opts.get("strace_exit_code", 0),
                            forced_kill=opts.get("forced_kill", False),
                        )

    def test_bounded_fifo_trace_capture_streams_enforces_bounds_truncation_and_clean_join(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            data_dir = root / "private" / "data"

            analyzer_nowriter, _, _, _, _, _ = make_analyzer_fixture(root / "nowriter")
            fifo_nowriter = root / "nowriter.fifo"
            os.mkfifo(fifo_nowriter, 0o600)
            capture_nowriter = OBSERVER_QUAL.BoundedFifoTraceCapture(
                fifo_path=fifo_nowriter,
                analyzer=analyzer_nowriter,
            )
            capture_nowriter.close(join_timeout_secs=2.0)
            self.assertFalse(capture_nowriter.thread_alive)
            summary_nowriter = capture_nowriter.summarize()
            self.assertFalse(summary_nowriter["writer_connected"])
            self.assertFalse(summary_nowriter["stream_eof"])

            def write_fifo(path: Path, data: bytes) -> None:
                fd = os.open(path, os.O_WRONLY)
                try:
                    try:
                        os.write(fd, data)
                    except BrokenPipeError:
                        return
                finally:
                    os.close(fd)

            analyzer_ok, node_bin, _, _, _, _ = make_analyzer_fixture(root / "clean")
            fifo_ok = root / "clean.fifo"
            os.mkfifo(fifo_ok, 0o600)
            capture_ok = OBSERVER_QUAL.BoundedFifoTraceCapture(
                fifo_path=fifo_ok,
                analyzer=analyzer_ok,
            )
            lines = build_clean_trace_lines(node_bin, 2001, data_dir)
            payload = ("\n".join(lines) + "\n").encode("utf-8")
            writer_thread = threading.Thread(target=write_fifo, args=(fifo_ok, payload), daemon=False)
            writer_thread.start()
            try:
                self.assertTrue(capture_ok.wait_until_eof(timeout_secs=3.0))
            finally:
                writer_thread.join(timeout=3.0)
                capture_ok.close(join_timeout_secs=2.0)
            self.assertFalse(capture_ok.thread_alive)
            ok_summary = capture_ok.summarize()
            self.assertTrue(ok_summary["writer_connected"])
            self.assertTrue(ok_summary["stream_eof"])
            self.assertFalse(ok_summary["overflowed"])
            self.assertEqual(ok_summary["total_bytes"], len(payload))
            self.assertEqual(ok_summary["trace_sha256"], hashlib.sha256(payload).hexdigest())
            OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                trace_summary=ok_summary,
                analyzer=analyzer_ok,
                verified_node_pid=2001,
                strace_exit_code=0,
                forced_kill=False,
            )

            analyzer_trunc, _, _, _, _, _ = make_analyzer_fixture(root / "line-trunc")
            fifo_trunc = root / "line-trunc.fifo"
            os.mkfifo(fifo_trunc, 0o600)
            trunc_overflow_calls: list[int] = []
            capture_trunc = OBSERVER_QUAL.BoundedFifoTraceCapture(
                fifo_path=fifo_trunc,
                analyzer=analyzer_trunc,
                max_total_bytes=65536,
                max_total_lines=100,
                max_line_bytes=32,
                on_overflow=lambda: trunc_overflow_calls.append(1),
            )
            writer_trunc = threading.Thread(
                target=write_fifo,
                args=(fifo_trunc, b'openat(AT_FDCWD, "/extremely/long/single/line/exceeding/32", O_RDONLY) = 3\n'),
                daemon=False,
            )
            writer_trunc.start()
            try:
                capture_trunc.wait_until_eof(timeout_secs=3.0)
            finally:
                writer_trunc.join(timeout=3.0)
                capture_trunc.close(join_timeout_secs=2.0)
            self.assertFalse(capture_trunc.thread_alive)
            self.assertTrue(capture_trunc.overflowed)
            self.assertEqual(len(trunc_overflow_calls), 1)
            trunc_summary = capture_trunc.summarize()
            self.assertEqual(trunc_summary["truncated_line_count"], 1)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "max line bound|truncated"):
                OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                    trace_summary=trunc_summary,
                    analyzer=analyzer_trunc,
                    verified_node_pid=2001,
                    strace_exit_code=0,
                    forced_kill=False,
                )

            analyzer_byte, _, _, _, _, _ = make_analyzer_fixture(root / "byte-cap")
            fifo_byte = root / "byte-cap.fifo"
            os.mkfifo(fifo_byte, 0o600)
            byte_overflow_calls: list[int] = []
            capture_byte = OBSERVER_QUAL.BoundedFifoTraceCapture(
                fifo_path=fifo_byte,
                analyzer=analyzer_byte,
                max_total_bytes=64,
                max_total_lines=100,
                on_overflow=lambda: byte_overflow_calls.append(1),
            )
            writer_byte = threading.Thread(
                target=write_fifo,
                args=(fifo_byte, b'openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 3\n' * 10),
                daemon=False,
            )
            writer_byte.start()
            try:
                capture_byte.wait_until_eof(timeout_secs=3.0)
            finally:
                writer_byte.join(timeout=3.0)
                capture_byte.close(join_timeout_secs=2.0)
            self.assertFalse(capture_byte.thread_alive)
            self.assertTrue(capture_byte.overflowed)
            self.assertEqual(len(byte_overflow_calls), 1)

            analyzer_eio, _, _, _, _, _ = make_analyzer_fixture(root / "eio")
            fifo_eio = root / "eio.fifo"
            os.mkfifo(fifo_eio, 0o600)
            real_os_read = os.read

            def eio_read(fd: int, n: int) -> bytes:
                if n > 64:
                    raise OSError(errno.EIO, "simulated fifo EIO")
                return real_os_read(fd, n)

            with mock.patch.object(OBSERVER_QUAL.os, "read", side_effect=eio_read):
                capture_eio = OBSERVER_QUAL.BoundedFifoTraceCapture(
                    fifo_path=fifo_eio,
                    analyzer=analyzer_eio,
                )
                writer_eio = threading.Thread(
                    target=write_fifo,
                    args=(fifo_eio, b'openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 3\n'),
                    daemon=False,
                )
                writer_eio.start()
                try:
                    self.assertFalse(capture_eio.wait_until_eof(timeout_secs=3.0))
                finally:
                    writer_eio.join(timeout=3.0)
                    capture_eio.close(join_timeout_secs=2.0)
            self.assertIs(os.read, real_os_read)
            self.assertFalse(capture_eio.thread_alive)
            self.assertFalse(capture_eio.stream_eof)
            self.assertIsNotNone(capture_eio.read_error)
            eio_summary = capture_eio.summarize()
            self.assertIsNotNone(eio_summary["read_error"])
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "read error"):
                OBSERVER_QUAL.validate_trace_completeness_and_zero_access(
                    trace_summary=eio_summary,
                    analyzer=analyzer_eio,
                    verified_node_pid=2001,
                    strace_exit_code=0,
                    forced_kill=False,
                )

    def test_inherited_model_fd_and_mmap_audit_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _, node_bin, isolated_home, staged_model, source_model, observer_cwd = (
                make_analyzer_fixture(root)
            )
            proc_root = root / "proc"
            proc_root.mkdir()
            benign_file = root / "benign.log"
            benign_file.write_text("ok", encoding="utf-8")

            make_fake_proc_entry(
                proc_root,
                4001,
                "arc-node",
                "S",
                4000,
                4000,
                1005,
                node_bin,
                fd_targets={0: "/dev/null", 3: benign_file},
                maps_text=f"7f000000-7f001000 r-xp 00000000 08:01 1 {node_bin}\n7f002000-7f003000 rw-p 00000000 00:00 0 [heap]\n",
            )
            audit = OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                pid_label="observer child",
                proc_entry=proc_root / "4001",
                isolated_home=isolated_home,
                staged_model_path=staged_model,
                source_model_path=source_model,
                model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                observer_cwd=observer_cwd,
            )
            self.assertEqual(audit["open_fd_count"], 2)
            self.assertEqual(audit["model_fd_count"], 0)
            self.assertEqual(audit["mapped_model_count"], 0)

            make_fake_proc_entry(
                proc_root,
                4001,
                "arc-node",
                "S",
                4000,
                4000,
                1005,
                node_bin,
                fd_targets={0: "/dev/null", 7: staged_model},
                maps_text=f"7f000000-7f001000 r-xp 00000000 08:01 1 {node_bin}\n",
            )
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "forbidden open model descriptor"):
                OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                    pid_label="observer child",
                    proc_entry=proc_root / "4001",
                    isolated_home=isolated_home,
                    staged_model_path=staged_model,
                    source_model_path=source_model,
                    model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                    observer_cwd=observer_cwd,
                )

            make_fake_proc_entry(
                proc_root,
                4001,
                "arc-node",
                "S",
                4000,
                4000,
                1005,
                node_bin,
                fd_targets={0: "/dev/null", 3: benign_file},
                maps_text=f"7f000000-7f001000 r-xp 00000000 08:01 1 {node_bin}\n",
            )
            real_readlink = os.readlink

            def readlink_eacces(path: Path) -> str:
                if Path(path).name == "3":
                    raise PermissionError(errno.EACCES, "denied")
                return real_readlink(path)

            with mock.patch.object(OBSERVER_QUAL.os, "readlink", side_effect=readlink_eacces):
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "cannot inspect open descriptor"):
                    OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                        pid_label="observer child",
                        proc_entry=proc_root / "4001",
                        isolated_home=isolated_home,
                        staged_model_path=staged_model,
                        source_model_path=source_model,
                        model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                        observer_cwd=observer_cwd,
                    )

            def readlink_enoent(path: Path) -> str:
                if Path(path).name == "3":
                    raise FileNotFoundError(errno.ENOENT, "ephemeral fd closed")
                return real_readlink(path)

            with mock.patch.object(OBSERVER_QUAL.os, "readlink", side_effect=readlink_enoent):
                ephemeral_audit = OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                    pid_label="observer child",
                    proc_entry=proc_root / "4001",
                    isolated_home=isolated_home,
                    staged_model_path=staged_model,
                    source_model_path=source_model,
                    model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                    observer_cwd=observer_cwd,
                )
            self.assertEqual(ephemeral_audit["model_fd_count"], 0)

            (proc_root / "4001" / "maps").unlink()
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "cannot read memory maps"):
                OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                    pid_label="observer child",
                    proc_entry=proc_root / "4001",
                    isolated_home=isolated_home,
                    staged_model_path=staged_model,
                    source_model_path=source_model,
                    model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                    observer_cwd=observer_cwd,
                )

            (proc_root / "4001" / "maps").write_text(
                "7f002000-7f003000 rw-p 00000000 00:00 0 [heap]\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "zero file-backed mappings"):
                OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                    pid_label="observer child",
                    proc_entry=proc_root / "4001",
                    isolated_home=isolated_home,
                    staged_model_path=staged_model,
                    source_model_path=source_model,
                    model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                    observer_cwd=observer_cwd,
                )

            make_fake_proc_entry(
                proc_root,
                4001,
                "arc-node",
                "S",
                4000,
                4000,
                1005,
                node_bin,
                fd_targets={0: "/dev/null"},
                maps_text=f"7f004000-7f005000 r--p 00000000 08:01 2 {staged_model} (deleted)\n",
            )
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "forbidden mapped model file"):
                OBSERVER_QUAL.inspect_proc_fds_and_maps_for_models(
                    pid_label="observer child",
                    proc_entry=proc_root / "4001",
                    isolated_home=isolated_home,
                    staged_model_path=staged_model,
                    source_model_path=source_model,
                    model_file_name="llama-2-7b-chat.Q4_K_M.gguf",
                    observer_cwd=observer_cwd,
                )

    def test_child_discovery_reads_executables_only_after_parent_and_group_match(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            proc_root = root / "proc"
            binary = root / "arc-node"
            binary.write_bytes(b"fixture")
            tracer_pid, child_pid = 4000, 4001
            make_fake_proc_entry(proc_root, 1, "root-service", "S", 0, 1, 100, binary)
            make_fake_proc_entry(proc_root, 2, "foreign-parent", "S", 1, tracer_pid, 200, binary)
            make_fake_proc_entry(proc_root, 3, "foreign-group", "S", tracer_pid, 5000, 300, binary)
            make_fake_proc_entry(proc_root, child_pid, "arc-node", "S", tracer_pid, tracer_pid, 400, binary)
            resolved_executables = []
            original_resolve = Path.resolve

            def checked_resolve(path: Path, strict: bool = False) -> Path:
                if path.name == "exe":
                    resolved_executables.append(int(path.parent.name))
                    if path.parent.name != str(child_pid):
                        raise PermissionError(errno.EACCES, "unrelated root-owned process", str(path))
                return original_resolve(path, strict=strict)

            with mock.patch.object(Path, "resolve", checked_resolve):
                child = OBSERVER_QUAL.discover_verified_traced_child(
                    tracer_pid, tracer_pid, binary, proc_root=proc_root
                )
            self.assertEqual(child.pid, child_pid)
            self.assertEqual(resolved_executables, [child_pid])

            def denied_candidate(path: Path, strict: bool = False) -> Path:
                if path == proc_root / str(child_pid) / "exe":
                    raise PermissionError(errno.EACCES, "owned candidate became unreadable", str(path))
                return original_resolve(path, strict=strict)

            with mock.patch.object(Path, "resolve", denied_candidate):
                with self.assertRaisesRegex(PermissionError, "owned candidate became unreadable"):
                    OBSERVER_QUAL.discover_verified_traced_child(
                        tracer_pid, tracer_pid, binary, proc_root=proc_root
                    )

    def test_pidfd_supervision_races_idempotency_overflow_disarm_and_unreaped_descendant_teardown(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            proc_root = root / "proc"
            proc_root.mkdir()
            strace_bin = root / "strace"
            strace_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            node_bin = root / "arc-node"
            node_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            other_bin = root / "other-bin"
            other_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")

            tracer_pid = 4000
            child_pid = 4001
            descendant_pid = 4002
            fake_pidfd = 77
            cld_exited = getattr(os, "CLD_EXITED", 1)

            with mock.patch.object(OBSERVER_QUAL.os, "pidfd_open", side_effect=OSError(errno.ENOSYS, "no pidfd"), create=True):
                with mock.patch.object(OBSERVER_QUAL.signal, "pidfd_send_signal", lambda _fd, _sig: None, create=True):
                    with self.assertRaisesRegex(
                        WORKER_QUAL.QualificationError,
                        "pidfd_open|pidfd/waitid supervision primitives unavailable",
                    ):
                        OBSERVER_QUAL.require_linux_supervision_primitives()

            make_fake_proc_entry(proc_root, tracer_pid, "strace", "S", 100, tracer_pid, 1000, strace_bin)
            make_fake_proc_entry(proc_root, child_pid, "arc-node (v1)", "S", tracer_pid, tracer_pid, 1005, node_bin)
            write_fake_fdinfo(proc_root, fake_pidfd, child_pid)

            closed_fds: list[int] = []
            pidfd_signals: list[tuple[int, int]] = []
            killpg_calls: list[tuple[int, int]] = []

            def pidfd_open_replaces_pid_before_validation(pid: int, _flags: int) -> int:
                make_fake_proc_entry(proc_root, pid, "unrelated", "S", 1, 9999, 88888, other_bin)
                return fake_pidfd

            class DummyProc:
                def __init__(self, pid: int, events: list[str] | None = None, rc: int = 0) -> None:
                    self.pid = pid
                    self.returncode: int | None = None
                    self._events = events if events is not None else []
                    self._rc = rc
                    self.wait_calls = 0

                def wait(self, timeout: float | None = None) -> int:
                    self.wait_calls += 1
                    self._events.append("reap")
                    self.returncode = self._rc
                    return self._rc

            sup_race_1 = OBSERVER_QUAL.OwnedTracedObserver(
                proc=DummyProc(tracer_pid),
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=pidfd_open_replaces_pid_before_validation,
                pidfd_send_signal_fn=lambda fd, sig: pidfd_signals.append((fd, sig)),
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=lambda _idtype, _id, _opts: None,
                killpg_fn=lambda pgid, sig: killpg_calls.append((pgid, sig)),
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "identity drifted"):
                sup_race_1.acquire_and_verify_child()
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertEqual(pidfd_signals, [])
            self.assertIsNone(sup_race_1.verified_child)

            closed_fds.clear()
            make_fake_proc_entry(proc_root, child_pid, "arc-node (v1)", "S", tracer_pid, tracer_pid, 1005, node_bin)
            write_fake_fdinfo(proc_root, fake_pidfd, -1)
            sup_race_2 = OBSERVER_QUAL.OwnedTracedObserver(
                proc=DummyProc(tracer_pid),
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda fd, sig: pidfd_signals.append((fd, sig)),
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=lambda _idtype, _id, _opts: None,
                killpg_fn=lambda pgid, sig: killpg_calls.append((pgid, sig)),
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "pidfd no longer binds"):
                sup_race_2.acquire_and_verify_child()
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertEqual(pidfd_signals, [])

            closed_fds.clear()
            pidfd_signals.clear()
            killpg_calls.clear()
            events_clean: list[str] = []
            make_fake_proc_entry(proc_root, child_pid, "arc-node", "S", tracer_pid, tracer_pid, 1005, node_bin)
            write_fake_fdinfo(proc_root, fake_pidfd, child_pid)
            leader_state = {"exited": False}
            waitid_calls: list[int] = []

            def waitid_clean(_idtype: int, _pid: int, _flags: int) -> object:
                waitid_calls.append(1)
                if leader_state["exited"]:
                    return SimpleNamespace(si_code=cld_exited, si_status=0)
                return None

            def send_sigterm_clean(fd: int, sig: int) -> None:
                pidfd_signals.append((fd, sig))
                events_clean.append(f"pidfd_sig:{fd}:{sig}")
                leader_state["exited"] = True

            proc_clean = DummyProc(tracer_pid, events=events_clean, rc=0)
            sup_clean = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_clean,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=send_sigterm_clean,
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=waitid_clean,
                killpg_fn=lambda pgid, sig: killpg_calls.append((pgid, sig)),
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            sup_clean.verify_tracer_identity()
            acquired = sup_clean.acquire_and_verify_child()
            self.assertIsNotNone(acquired)
            self.assertTrue(sup_clean.request_overflow_abort())
            self.assertEqual(killpg_calls, [(tracer_pid, signal.SIGTERM)])
            killpg_calls.clear()

            sup_clean.disarm_overflow_callbacks()
            self.assertFalse(sup_clean.request_overflow_abort())
            self.assertEqual(killpg_calls, [])

            res1 = sup_clean.shutdown_and_reap(grace_secs=2.0, descendant_drain_secs=0.05, kill_wait_secs=0.2)
            self.assertEqual(res1.exit_code, 0)
            self.assertFalse(res1.forced_kill)
            self.assertTrue(res1.signaled_cleanly)
            self.assertTrue(res1.reaped)
            self.assertEqual(res1.surviving_descendants, ())
            self.assertEqual(pidfd_signals, [(fake_pidfd, signal.SIGTERM)])
            self.assertEqual(killpg_calls, [])
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertEqual(proc_clean.wait_calls, 1)

            waitid_count_after_reap = len(waitid_calls)
            res2 = sup_clean.shutdown_and_reap(grace_secs=2.0, descendant_drain_secs=0.05, kill_wait_secs=0.2)
            self.assertEqual(res2, res1)
            self.assertEqual(len(pidfd_signals), 1)
            self.assertEqual(killpg_calls, [])
            self.assertEqual(len(waitid_calls), waitid_count_after_reap)
            self.assertEqual(proc_clean.wait_calls, 1)
            self.assertFalse(sup_clean.request_overflow_abort())
            self.assertEqual(killpg_calls, [])

            events_orphan: list[str] = []
            descendant_alive = {"alive": True}
            proc_orphan = DummyProc(tracer_pid, events=events_orphan, rc=0)

            def killpg_orphan(pgid: int, sig: int) -> None:
                events_orphan.append(f"killpg:{pgid}:{sig}")
                self.assertEqual(proc_orphan.wait_calls, 0)
                if sig == signal.SIGKILL:
                    descendant_alive["alive"] = False

            def list_pgid_orphan(_pgid: int, _pr: Path) -> list[int]:
                if descendant_alive["alive"]:
                    return [tracer_pid, descendant_pid]
                return []

            sup_orphan = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_orphan,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda _fd, _sig: self.fail("leader already exited; must not SIGTERM child"),
                close_fd_fn=lambda _fd: None,
                waitid_fn=lambda _idtype, _pid, _flags: SimpleNamespace(si_code=cld_exited, si_status=0),
                killpg_fn=killpg_orphan,
                list_pgid_pids_fn=list_pgid_orphan,
            )
            res_orphan = sup_orphan.shutdown_and_reap(
                grace_secs=0.1,
                descendant_drain_secs=0.05,
                kill_wait_secs=0.2,
            )
            self.assertTrue(res_orphan.forced_kill)
            self.assertTrue(res_orphan.reaped)
            self.assertEqual(res_orphan.surviving_descendants, ())
            self.assertEqual(events_orphan, [f"killpg:{tracer_pid}:{signal.SIGKILL}", "reap"])

            pidfd_signals.clear()
            killpg_calls.clear()
            write_fake_fdinfo(proc_root, fake_pidfd, child_pid)
            make_fake_proc_entry(proc_root, child_pid, "arc-node", "S", tracer_pid, tracer_pid, 1005, node_bin)
            drifted_state = {"exited": False}
            proc_drifted = DummyProc(tracer_pid, rc=-9)

            def killpg_drifted(pgid: int, sig: int) -> None:
                killpg_calls.append((pgid, sig))
                self.assertEqual(proc_drifted.wait_calls, 0)
                drifted_state["exited"] = True

            sup_drifted = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_drifted,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda fd, sig: pidfd_signals.append((fd, sig)),
                close_fd_fn=lambda _fd: None,
                waitid_fn=lambda _idtype, _pid, _flags: (
                    SimpleNamespace(si_code=getattr(os, "CLD_KILLED", 2), si_status=9)
                    if drifted_state["exited"]
                    else None
                ),
                killpg_fn=killpg_drifted,
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            self.assertIsNotNone(sup_drifted.acquire_and_verify_child())
            write_fake_fdinfo(proc_root, fake_pidfd, -1)
            res_drifted = sup_drifted.shutdown_and_reap(
                grace_secs=0.1,
                descendant_drain_secs=0.05,
                kill_wait_secs=0.2,
            )
            self.assertEqual(pidfd_signals, [])
            self.assertFalse(res_drifted.signaled_cleanly)
            self.assertTrue(res_drifted.forced_kill)
            self.assertTrue(res_drifted.reaped)
            self.assertEqual(killpg_calls, [(tracer_pid, signal.SIGKILL)])

            closed_fds.clear()
            write_fake_fdinfo(proc_root, fake_pidfd, child_pid)
            sup_acq_int = OBSERVER_QUAL.OwnedTracedObserver(
                proc=DummyProc(tracer_pid),
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda _fd, _sig: None,
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=lambda _idtype, _pid, _flags: None,
                killpg_fn=lambda _pgid, _sig: None,
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            with mock.patch.object(
                OBSERVER_QUAL,
                "validate_pidfd_child_identity",
                side_effect=WORKER_QUAL.QualificationInterrupted(signal.SIGTERM),
            ):
                with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                    sup_acq_int.acquire_and_verify_child()
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertIsNone(sup_acq_int.verified_child)

            closed_fds.clear()
            killpg_calls.clear()
            int_state = {"waitid_count": 0, "killed": False}
            proc_int = DummyProc(tracer_pid, rc=-9)

            def waitid_interrupt_once(_idtype: int, _pid: int, _flags: int) -> object:
                int_state["waitid_count"] += 1
                if int_state["waitid_count"] == 2:
                    raise WORKER_QUAL.QualificationInterrupted(signal.SIGTERM)
                if int_state["killed"]:
                    return SimpleNamespace(si_code=getattr(os, "CLD_KILLED", 2), si_status=9)
                return None

            def killpg_on_interrupt(pgid: int, sig: int) -> None:
                killpg_calls.append((pgid, sig))
                self.assertEqual(proc_int.wait_calls, 0)
                if sig == signal.SIGKILL:
                    int_state["killed"] = True

            sup_mid_int = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_int,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda _fd, _sig: None,
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=waitid_interrupt_once,
                killpg_fn=killpg_on_interrupt,
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            self.assertIsNotNone(sup_mid_int.acquire_and_verify_child())
            with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                sup_mid_int.shutdown_and_reap(
                    grace_secs=1.0,
                    descendant_drain_secs=0.05,
                    kill_wait_secs=0.2,
                )
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertEqual(killpg_calls, [(tracer_pid, signal.SIGKILL)])
            self.assertEqual(proc_int.wait_calls, 1)
            self.assertTrue(sup_mid_int.reaped)
            cached = sup_mid_int.shutdown_and_reap(grace_secs=1.0, descendant_drain_secs=0.05, kill_wait_secs=0.2)
            self.assertTrue(cached.forced_kill)
            self.assertEqual(len(killpg_calls), 1)

            closed_fds.clear()
            proc_oserr = DummyProc(tracer_pid, rc=0)

            def killpg_eperm(_pgid: int, _sig: int) -> None:
                raise PermissionError(errno.EPERM, "simulated killpg EPERM")

            def list_pgid_oserr(_pgid: int, _pr: Path) -> list[int]:
                raise OSError(errno.EIO, "simulated proc read error")

            sup_oserr = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_oserr,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda _fd, _sig: None,
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=lambda _idtype, _pid, _flags: SimpleNamespace(si_code=cld_exited, si_status=0),
                killpg_fn=killpg_eperm,
                list_pgid_pids_fn=list_pgid_oserr,
            )
            self.assertIsNotNone(sup_oserr.acquire_and_verify_child())
            res_oserr = sup_oserr.shutdown_and_reap(
                grace_secs=0.1,
                descendant_drain_secs=0.05,
                kill_wait_secs=0.1,
            )
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertTrue(res_oserr.forced_kill)
            self.assertTrue(res_oserr.reaped)
            self.assertTrue(res_oserr.teardown_errors)

            closed_fds.clear()
            pidfd_signals.clear()
            killpg_calls.clear()
            write_fake_fdinfo(proc_root, fake_pidfd, child_pid)
            make_fake_proc_entry(proc_root, child_pid, "arc-node", "S", tracer_pid, tracer_pid, 1005, node_bin)
            post_kill_state = {"sigkill_sent": False, "post_kill_polls": 0}
            proc_post_kill_int = DummyProc(tracer_pid, rc=-9)

            def waitid_post_kill_interrupt_then_delayed_exit(
                _idtype: int,
                _pid: int,
                _flags: int,
            ) -> object:
                if not post_kill_state["sigkill_sent"]:
                    return None
                post_kill_state["post_kill_polls"] += 1
                if post_kill_state["post_kill_polls"] == 1:
                    raise WORKER_QUAL.QualificationInterrupted(signal.SIGTERM)
                if post_kill_state["post_kill_polls"] == 2:
                    return None
                return SimpleNamespace(si_code=getattr(os, "CLD_KILLED", 2), si_status=9)

            def killpg_post_kill_int(pgid: int, sig: int) -> None:
                self.assertEqual(proc_post_kill_int.wait_calls, 0)
                killpg_calls.append((pgid, sig))
                if sig == signal.SIGKILL:
                    post_kill_state["sigkill_sent"] = True

            sup_post_kill_int = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_post_kill_int,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda fd, sig: pidfd_signals.append((fd, sig)),
                close_fd_fn=lambda fd: closed_fds.append(fd),
                waitid_fn=waitid_post_kill_interrupt_then_delayed_exit,
                killpg_fn=killpg_post_kill_int,
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            self.assertIsNotNone(sup_post_kill_int.acquire_and_verify_child())
            with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                sup_post_kill_int.shutdown_and_reap(
                    grace_secs=0.0,
                    descendant_drain_secs=0.05,
                    kill_wait_secs=1.0,
                )
            self.assertEqual(post_kill_state["post_kill_polls"], 3)
            self.assertEqual(closed_fds, [fake_pidfd])
            self.assertEqual(pidfd_signals, [(fake_pidfd, signal.SIGTERM)])
            self.assertEqual(killpg_calls, [(tracer_pid, signal.SIGKILL)])
            self.assertEqual(proc_post_kill_int.wait_calls, 1)
            self.assertTrue(sup_post_kill_int.reaped)
            cached_post_kill = sup_post_kill_int.shutdown_and_reap(
                grace_secs=0.0,
                descendant_drain_secs=0.05,
                kill_wait_secs=1.0,
            )
            self.assertTrue(cached_post_kill.reaped)
            self.assertTrue(cached_post_kill.forced_kill)
            self.assertEqual(cached_post_kill.exit_code, -9)
            self.assertEqual(proc_post_kill_int.wait_calls, 1)
            self.assertEqual(pidfd_signals, [(fake_pidfd, signal.SIGTERM)])
            self.assertEqual(killpg_calls, [(tracer_pid, signal.SIGKILL)])
            self.assertFalse(sup_post_kill_int.request_overflow_abort())
            self.assertEqual(killpg_calls, [(tracer_pid, signal.SIGKILL)])

            events_desc_int: list[str] = []
            desc_state = {"sigkill_sent": False, "post_kill_scans": 0}
            proc_desc_int = DummyProc(tracer_pid, events=events_desc_int, rc=0)

            def killpg_desc_int(pgid: int, sig: int) -> None:
                self.assertEqual(proc_desc_int.wait_calls, 0)
                events_desc_int.append(f"killpg:{pgid}:{sig}")
                if sig == signal.SIGKILL:
                    desc_state["sigkill_sent"] = True

            def list_pgid_desc_int(_pgid: int, _pr: Path) -> list[int]:
                self.assertEqual(proc_desc_int.wait_calls, 0)
                if not desc_state["sigkill_sent"]:
                    return [tracer_pid, descendant_pid]
                desc_state["post_kill_scans"] += 1
                if desc_state["post_kill_scans"] == 1:
                    events_desc_int.append("post_kill_desc_interrupt")
                    raise WORKER_QUAL.QualificationInterrupted(signal.SIGTERM)
                if desc_state["post_kill_scans"] == 2:
                    events_desc_int.append("post_kill_desc_alive")
                    return [tracer_pid, descendant_pid]
                events_desc_int.append("post_kill_desc_empty")
                return []

            sup_desc_int = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_desc_int,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda _fd, _sig: self.fail("leader already exited; must not SIGTERM child"),
                close_fd_fn=lambda _fd: None,
                waitid_fn=lambda _idtype, _pid, _flags: SimpleNamespace(si_code=cld_exited, si_status=0),
                killpg_fn=killpg_desc_int,
                list_pgid_pids_fn=list_pgid_desc_int,
            )
            with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                sup_desc_int.shutdown_and_reap(
                    grace_secs=0.1,
                    descendant_drain_secs=0.0,
                    kill_wait_secs=1.0,
                )
            self.assertEqual(desc_state["post_kill_scans"], 3)
            self.assertEqual(proc_desc_int.wait_calls, 1)
            self.assertTrue(sup_desc_int.reaped)
            self.assertEqual(
                events_desc_int,
                [
                    f"killpg:{tracer_pid}:{signal.SIGKILL}",
                    "post_kill_desc_interrupt",
                    "post_kill_desc_alive",
                    "post_kill_desc_empty",
                    "reap",
                ],
            )
            cached_desc_int = sup_desc_int.shutdown_and_reap(
                grace_secs=0.1,
                descendant_drain_secs=0.0,
                kill_wait_secs=1.0,
            )
            self.assertTrue(cached_desc_int.reaped)
            self.assertTrue(cached_desc_int.forced_kill)
            self.assertEqual(cached_desc_int.surviving_descendants, ())
            self.assertEqual(proc_desc_int.wait_calls, 1)
            self.assertEqual(events_desc_int.count(f"killpg:{tracer_pid}:{signal.SIGKILL}"), 1)

            retry_state = {"leader_exited": False}
            retry_killpg_calls: list[tuple[int, int]] = []
            proc_retry = DummyProc(tracer_pid, rc=-9)

            def killpg_retry(pgid: int, sig: int) -> None:
                self.assertEqual(proc_retry.wait_calls, 0)
                retry_killpg_calls.append((pgid, sig))
                if len(retry_killpg_calls) >= 2 and sig == signal.SIGKILL:
                    retry_state["leader_exited"] = True

            sup_retry = OBSERVER_QUAL.OwnedTracedObserver(
                proc=proc_retry,
                expected_tracer_binary=strace_bin,
                expected_child_binary=node_bin,
                proc_root=proc_root,
                pidfd_open_fn=lambda _pid, _flags: fake_pidfd,
                pidfd_send_signal_fn=lambda _fd, _sig: None,
                close_fd_fn=lambda _fd: None,
                waitid_fn=lambda _idtype, _pid, _flags: (
                    SimpleNamespace(si_code=getattr(os, "CLD_KILLED", 2), si_status=9)
                    if retry_state["leader_exited"]
                    else None
                ),
                killpg_fn=killpg_retry,
                list_pgid_pids_fn=lambda _pgid, _pr: [],
            )
            res_unreaped = sup_retry.shutdown_and_reap(
                grace_secs=0.0,
                descendant_drain_secs=0.0,
                kill_wait_secs=0.0,
            )
            self.assertFalse(res_unreaped.reaped)
            self.assertTrue(res_unreaped.forced_kill)
            self.assertFalse(sup_retry.reaped)
            self.assertEqual(proc_retry.wait_calls, 0)
            self.assertEqual(retry_killpg_calls, [(tracer_pid, signal.SIGKILL)])

            res_reaped = sup_retry.shutdown_and_reap(
                grace_secs=0.0,
                descendant_drain_secs=0.0,
                kill_wait_secs=0.5,
            )
            self.assertTrue(res_reaped.reaped)
            self.assertTrue(res_reaped.forced_kill)
            self.assertEqual(res_reaped.exit_code, -9)
            self.assertTrue(sup_retry.reaped)
            self.assertEqual(proc_retry.wait_calls, 1)
            self.assertEqual(
                retry_killpg_calls,
                [(tracer_pid, signal.SIGKILL), (tracer_pid, signal.SIGKILL)],
            )

            res_cached_after_retry = sup_retry.shutdown_and_reap(
                grace_secs=0.0,
                descendant_drain_secs=0.0,
                kill_wait_secs=0.5,
            )
            self.assertEqual(res_cached_after_retry, res_reaped)
            self.assertEqual(proc_retry.wait_calls, 1)
            self.assertEqual(len(retry_killpg_calls), 2)

    def test_loopback_observer_peer_permits_reads_forbids_mutations_and_drains(self) -> None:
        peer = OBSERVER_QUAL.LoopbackObserverPeer()
        peer_port = peer.port
        try:
            for method, path in (
                ("GET", "/network/info"),
                ("GET", "/health"),
                ("GET", "/shards"),
                ("GET", "/community/list"),
                ("HEAD", "/health"),
            ):
                resp = WORKER_QUAL.http_request(peer_port, method, path, timeout_secs=2.0)
                self.assertEqual(resp.status, 200)
            snap = peer.snapshot()
            self.assertEqual(snap["permitted_get_count"], 5)
            self.assertEqual(snap["forbidden_request_count"], 0)
            OBSERVER_QUAL.validate_observer_peer_traffic(snap)
        finally:
            peer.close(timeout_secs=3.0)
        WORKER_QUAL.verify_loopback_port_released(peer_port, timeout_secs=2.0)

        signed_body = {
            "version": 2,
            "target_coordinator": WORKER_QUAL.FAKE_COORDINATOR_ADDRESS_HEX,
            "nonce": "99" * 32,
            "signature": {"Ed25519": {"public_key": [1] * 32, "signature": [2] * 64}},
        }
        forbidden_cases = (
            ("POST", "/community/register", signed_body),
            ("POST", "/community/heartbeat", signed_body),
            ("POST", "/community/claim_work", signed_body),
            ("POST", "/community/submit_work", signed_body),
            ("POST", "/community/region", signed_body),
            ("POST", "/community/shards/lease", signed_body),
            ("POST", "/shards/announce", signed_body),
            ("POST", "/inference/run", {"prompt": "hi"}),
            ("PUT", "/network/info", {}),
            ("DELETE", "/health", None),
            ("GET", "/community/register", None),
            ("GET", "/health", {"unexpected": True}),
        )
        for method, path, body in forbidden_cases:
            with self.subTest(method=method, path=path, has_body=body is not None):
                bad_peer = OBSERVER_QUAL.LoopbackObserverPeer()
                try:
                    resp = WORKER_QUAL.http_request(
                        bad_peer.port,
                        method,
                        path,
                        json_payload=body,
                        timeout_secs=2.0,
                    )
                    self.assertEqual(resp.status, 403)
                    snap = bad_peer.snapshot()
                    self.assertEqual(snap["forbidden_request_count"], 1)
                    if body is signed_body:
                        self.assertTrue(snap["requests"][0]["signed_envelope_present"])
                    with self.assertRaisesRegex(
                        WORKER_QUAL.QualificationError,
                        "forbidden mutating/community request",
                    ):
                        OBSERVER_QUAL.validate_observer_peer_traffic(snap)
                finally:
                    bad_peer.close(timeout_secs=3.0)

        overflow_peer = OBSERVER_QUAL.LoopbackObserverPeer(max_captured_requests=2)
        try:
            for _ in range(3):
                resp = WORKER_QUAL.http_request(overflow_peer.port, "GET", "/health", timeout_secs=2.0)
                self.assertEqual(resp.status, 200)
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "overflowed"):
                OBSERVER_QUAL.validate_observer_peer_traffic(overflow_peer.snapshot())
        finally:
            overflow_peer.close(timeout_secs=3.0)

    def test_observer_health_readiness_and_worker_status_validators(self) -> None:
        ok_health = make_http_result(200, {}, valid_observer_health_body())
        OBSERVER_QUAL.validate_observer_health(ok_health, "0.8.29", VALID_BINARY_SHA)

        pending_sha_health = make_http_result(
            200,
            {},
            valid_observer_health_body(binary_sha256=None),
        )
        OBSERVER_QUAL.validate_observer_health(
            pending_sha_health,
            "0.8.29",
            VALID_BINARY_SHA,
            require_binary_sha256=False,
        )
        with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "binary_sha256"):
            OBSERVER_QUAL.validate_observer_health(
                pending_sha_health,
                "0.8.29",
                VALID_BINARY_SHA,
                require_binary_sha256=True,
            )

        bad_health_mutations = (
            ("status_loading", {"status": "loading"}, "loading state"),
            ("startup_phase_present", {"startup_phase": "loading_model"}, "startup_phase"),
            ("wrong_version", {"version": "0.8.28"}, "version mismatch"),
            ("chain_enabled", {"chain_participation_enabled": True}, "chain_participation_enabled"),
            ("nonzero_peers", {"peers": 1}, "peers=0"),
            ("wrong_binary_sha", {"binary_sha256": "c" * 64}, "binary_sha256 mismatch"),
            ("missing_candle", {"features": []}, "candle"),
            ("forbidden_benchmark_feature", {"features": ["candle", "benchmark-tools"]}, "benchmark-tools"),
        )
        for label, patch, pattern in bad_health_mutations:
            with self.subTest(health_case=label):
                body = valid_observer_health_body()
                body.update(patch)
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, pattern):
                    OBSERVER_QUAL.validate_observer_health(
                        make_http_result(200, {}, body),
                        "0.8.29",
                        VALID_BINARY_SHA,
                    )

        ok_readiness = make_http_result(
            200,
            {"x-arc-community-dispatch": "model_identity_unavailable"},
            valid_observer_readiness_body(),
        )
        OBSERVER_QUAL.validate_observer_readiness(ok_readiness)

        with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "x-arc-community-dispatch"):
            OBSERVER_QUAL.validate_observer_readiness(
                make_http_result(200, {"x-arc-community-dispatch": "ready"}, valid_observer_readiness_body())
            )

        bad_readiness_mutations = (
            ("local_model_ready", {"local_model_ready": True}, "local_model_ready"),
            ("safe_to_dispatch", {"safe_to_dispatch": True}, "safe_to_dispatch"),
            ("community_dispatch_ready", {"community_dispatch_ready": True}, "community_dispatch_ready"),
            ("sharded_pipeline_ready", {"sharded_pipeline_ready": True}, "sharded_pipeline_ready"),
            ("model_id_set", {"model_id": "0x" + "44" * 32}, "model_id must be null"),
            ("live_workers", {"live_community_workers": 1}, "live_community_workers"),
            ("wrong_profile", {"required_community_execution_profile": "float32"}, "execution_profile"),
            ("mutation_free_false", {"mutation_free_observation": False}, "mutation_free_observation"),
            ("extra_key", {"unexpected": 1}, "keys mismatch"),
        )
        for label, patch, pattern in bad_readiness_mutations:
            with self.subTest(readiness_case=label):
                body = valid_observer_readiness_body()
                body.update(patch)
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, pattern):
                    OBSERVER_QUAL.validate_observer_readiness(
                        make_http_result(
                            200,
                            {"x-arc-community-dispatch": "model_identity_unavailable"},
                            body,
                        )
                    )

        OBSERVER_QUAL.validate_observer_worker_status_absent(make_http_result(404, {}, {"error": "not found"}))
        for bad_status in (200, 503):
            with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "must return HTTP 404"):
                OBSERVER_QUAL.validate_observer_worker_status_absent(make_http_result(bad_status, {}, {}))

    def test_evidence_privacy_redaction_and_size_bounds_gate(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            evidence_dir = root / "evidence"
            private_dir = root / "private-secret-dir"
            evidence_dir.mkdir()
            private_dir.mkdir(mode=0o700)

            identity = WORKER_QUAL.PersistentIdentity(
                keyfile_path=private_dir / "worker-identity.json",
                address_hex=VALID_ADDR,
                public_key_hex=VALID_PUB,
                secret_key_hex=VALID_SECRET,
            )
            rules = OBSERVER_QUAL.build_redaction_rules(
                private_dir=private_dir,
                isolated_home=private_dir / "home",
                isolated_tmp=private_dir / "tmp",
                data_dir=private_dir / "data",
                observer_cwd=private_dir / "cwd",
                source_model_path=root / "model-dir" / "llama.gguf",
                trace_fifo_path=private_dir / "trace" / "observer.fifo",
                identity=identity,
                extra_private_paths=(("/alias/private-dir", "<private_dir>"),),
            )
            scrubbed = OBSERVER_QUAL.redact_text(
                f"key={VALID_SECRET.upper()} path={private_dir}/home/.arc-models/llama2-7b.gguf alias=/alias/private-dir",
                rules,
            )
            self.assertNotIn(VALID_SECRET, scrubbed.lower())
            self.assertNotIn(str(private_dir), scrubbed)
            self.assertNotIn("/alias/private-dir", scrubbed)
            self.assertIn("<isolated_home>/.arc-models/llama2-7b.gguf", scrubbed)

            (evidence_dir / "summary.json").write_text('{"pass": true}\n', encoding="utf-8")
            report = OBSERVER_QUAL.assert_evidence_privacy_and_bounds(
                evidence_dir=evidence_dir,
                forbidden_secrets=(VALID_SECRET,),
                forbidden_paths=(str(private_dir),),
                max_file_bytes=4096,
                max_total_bytes=8192,
            )
            self.assertTrue(report["redacted_no_raw_traces_or_private_paths"])
            self.assertEqual(report["file_count"], 1)

            leak_cases = (
                ("secret_hex", "bad.log", f"leaked {VALID_SECRET.upper()}\n", "secret material leaked"),
                ("secret_key_field", "bad.json", '{"secret_key": "abc"}\n', "secret_key field leaked"),
                ("private_path", "bad.log", f"dir={str(private_dir).upper()}\n", "private path leaked"),
                ("raw_openat", "bad.log", 'openat(AT_FDCWD, "/etc/hosts", O_RDONLY) = 3\n', "raw strace trace output"),
                ("raw_exited", "bad.log", "+++ exited with 0 +++\n", "raw strace trace output"),
                ("raw_unfinished", "bad.log", "openat(AT_FDCWD, <unfinished ...>\n", "raw strace trace output"),
                ("forbidden_gguf", "copied.gguf", "x", "forbidden artifact type"),
                ("forbidden_trace", "raw.trace", "x", "forbidden artifact type"),
                ("oversized_file", "big.log", "a" * 5000, "exceeds byte cap"),
            )
            for label, fname, content, pattern in leak_cases:
                with self.subTest(leak=label):
                    target = evidence_dir / fname
                    target.write_text(content, encoding="utf-8")
                    try:
                        with self.assertRaisesRegex(WORKER_QUAL.QualificationError, pattern):
                            OBSERVER_QUAL.assert_evidence_privacy_and_bounds(
                                evidence_dir=evidence_dir,
                                forbidden_secrets=(VALID_SECRET,),
                                forbidden_paths=(str(private_dir),),
                                max_file_bytes=4096,
                                max_total_bytes=8192,
                            )
                    finally:
                        target.unlink()

            (evidence_dir / "part1.log").write_text("a" * 3000, encoding="utf-8")
            (evidence_dir / "part2.log").write_text("b" * 3000, encoding="utf-8")
            (evidence_dir / "part3.log").write_text("c" * 3000, encoding="utf-8")
            try:
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "total evidence directory size"):
                    OBSERVER_QUAL.assert_evidence_privacy_and_bounds(
                        evidence_dir=evidence_dir,
                        forbidden_secrets=(VALID_SECRET,),
                        forbidden_paths=(str(private_dir),),
                        max_file_bytes=4096,
                        max_total_bytes=8192,
                    )
            finally:
                for idx in (1, 2, 3):
                    (evidence_dir / f"part{idx}.log").unlink()

            link_path = evidence_dir / "escape.log"
            link_path.symlink_to(private_dir)
            try:
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "must not contain symlinks"):
                    OBSERVER_QUAL.assert_evidence_privacy_and_bounds(
                        evidence_dir=evidence_dir,
                        forbidden_secrets=(VALID_SECRET,),
                        forbidden_paths=(str(private_dir),),
                    )
            finally:
                link_path.unlink()

    def test_signal_during_acquisition_waits_for_owned_handle_assignment(self) -> None:
        previous = signal.getsignal(signal.SIGTERM)
        owned: list[object] = []

        def acquire_handle() -> object:
            handler = signal.getsignal(signal.SIGTERM)
            self.assertTrue(callable(handler))
            handler(signal.SIGTERM, None)
            return object()

        with WORKER_QUAL.TerminationSignalGuard() as guard:
            with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                with guard.defer_interruptions():
                    with guard.defer_interruptions():
                        handle = acquire_handle()
                    owned.append(handle)
                    self.assertEqual(guard.received_signal, signal.SIGTERM)
            self.assertEqual(len(owned), 1)
            signal.getsignal(signal.SIGTERM)(signal.SIGTERM, None)
            self.assertEqual(guard.additional_signals, [signal.SIGTERM])
            with guard.defer_interruptions():
                owned.clear()
        self.assertEqual(signal.getsignal(signal.SIGTERM), previous)
        self.assertEqual(owned, [])

        with WORKER_QUAL.TerminationSignalGuard() as guard:
            with self.assertRaisesRegex(OSError, "acquisition failed"):
                with guard.defer_interruptions():
                    raise OSError("acquisition failed")
            self.assertIsNone(guard.received_signal)

    def test_phase_failure_tears_down_readers_and_supervisor_without_orphans(self) -> None:
        model_bytes = b"observer-phase-failure-fixture" * 8
        pins = make_pins_for_bytes(model_bytes)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            node_bin = root / "arc-node"
            node_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            os.chmod(node_bin, 0o755)
            strace_bin = root / "strace"
            strace_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            os.chmod(strace_bin, 0o755)
            model_dir = root / "models"
            model_dir.mkdir()
            source_model = model_dir / "llama-2-7b-chat.Q4_K_M.gguf"
            source_model.write_bytes(model_bytes)
            private_dir = root / "private"
            private_dir.mkdir(mode=0o700)
            isolated_home = private_dir / "home"
            data_dir = private_dir / "data"
            observer_cwd = private_dir / "cwd"
            trace_dir = private_dir / "trace"
            for directory in (isolated_home, data_dir, observer_cwd, trace_dir):
                directory.mkdir(mode=0o700)
            staged_fixture = OBSERVER_QUAL.stage_verified_default_model(source_model, isolated_home, pins)
            trace_fifo = trace_dir / "observer.fifo"
            evidence_dir = root / "evidence"
            evidence_dir.mkdir()
            keyfile = private_dir / "id.json"
            write_keyfile(keyfile)
            identity = WORKER_QUAL.PersistentIdentity(
                keyfile_path=keyfile,
                address_hex=VALID_ADDR,
                public_key_hex=VALID_PUB,
                secret_key_hex=VALID_SECRET,
            )
            genesis_path = root / "genesis.toml"
            genesis_path.write_text('[chain]\nname = "arc-testnet"\n', encoding="utf-8")

            pipe_r, pipe_w = os.pipe()
            pipe_stream = os.fdopen(pipe_r, "rb", buffering=0)
            os.write(pipe_w, b"simulated startup error\n")
            os.close(pipe_w)

            created_supervisors: list[object] = []
            created_captures: list[object] = []
            orig_fifo_cls = OBSERVER_QUAL.BoundedFifoTraceCapture

            class FakePopen:
                def __init__(self, *_args: object, **_kwargs: object) -> None:
                    self.pid = 424242
                    self.stdout = pipe_stream
                    self.returncode: int | None = None

                def wait(self, timeout: float | None = None) -> int:
                    self.returncode = 0
                    return 0

            class RecordingSupervisor:
                def __init__(self, **_kwargs: object) -> None:
                    self.reaped = False
                    self.disarmed = False
                    self.shutdown_calls = 0
                    created_supervisors.append(self)

                def disarm_overflow_callbacks(self) -> None:
                    self.disarmed = True

                def request_overflow_abort(self) -> bool:
                    return False

                def shutdown_and_reap(self, **_kwargs: object) -> object:
                    self.shutdown_calls += 1
                    self.reaped = True
                    return OBSERVER_QUAL.TeardownResult(
                        exit_code=0,
                        forced_kill=False,
                        signaled_cleanly=True,
                        reaped=True,
                        surviving_descendants=(),
                    )

            def make_recording_fifo(*args: object, **kwargs: object) -> object:
                cap = orig_fifo_cls(*args, **kwargs)
                created_captures.append(cap)
                return cap

            peer = OBSERVER_QUAL.LoopbackObserverPeer()
            try:
                with (
                    mock.patch.object(OBSERVER_QUAL, "require_linux_supervision_primitives", return_value=None),
                    mock.patch.object(
                        OBSERVER_QUAL,
                        "inspect_proc_fds_and_maps_for_models",
                        return_value={"open_fd_count": 3, "model_fd_count": 0, "mapped_paths_checked": 1, "mapped_model_count": 0},
                    ),
                    mock.patch.object(OBSERVER_QUAL.subprocess, "Popen", FakePopen),
                    mock.patch.object(OBSERVER_QUAL, "OwnedTracedObserver", RecordingSupervisor),
                    mock.patch.object(OBSERVER_QUAL, "BoundedFifoTraceCapture", side_effect=make_recording_fifo),
                    mock.patch.object(
                        OBSERVER_QUAL,
                        "wait_for_observer_ready",
                        side_effect=WORKER_QUAL.QualificationError("simulated ready timeout"),
                    ),
                ):
                    with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "simulated ready timeout"):
                        OBSERVER_QUAL.run_observer_model_policy_phase(
                            node_binary=node_bin,
                            strace_binary=strace_bin,
                            pins=pins,
                            expected_version="0.8.29",
                            binary_info={"sha256": VALID_BINARY_SHA, "bytes": 10},
                            data_dir=data_dir,
                            observer_cwd=observer_cwd,
                            isolated_home=isolated_home,
                            genesis_path=genesis_path,
                            identity=identity,
                            staged_fixture=staged_fixture,
                            peer_server=peer,
                            child_env={"PATH": "/usr/bin"},
                            trace_fifo_path=trace_fifo,
                            trace_summary_path=evidence_dir / "trace-summary.json",
                            redacted_log_path=evidence_dir / "observer-redacted.log",
                            redaction_rules=(),
                            ready_timeout_secs=1.0,
                            observation_secs=1.0,
                            sigterm_timeout_secs=1.0,
                            post_exit_settle_secs=0.0,
                        )
            finally:
                peer.close(timeout_secs=3.0)

            self.assertEqual(len(created_supervisors), 1)
            sup = created_supervisors[0]
            self.assertTrue(sup.disarmed)
            self.assertTrue(sup.reaped)
            self.assertEqual(sup.shutdown_calls, 1)
            self.assertEqual(len(created_captures), 1)
            self.assertFalse(created_captures[0].thread_alive)
            self.assertFalse(trace_fifo.exists())
            self.assertTrue((evidence_dir / "trace-summary.json").is_file())
            self.assertTrue((evidence_dir / "observer-redacted.log").is_file())

            pipe_r2, pipe_w2 = os.pipe()
            pipe_stream2 = os.fdopen(pipe_r2, "rb", buffering=0)
            os.close(pipe_w2)
            created_supervisors.clear()
            created_captures.clear()
            supervisor_init_calls = {"count": 0}

            class FakePopen2:
                def __init__(self, *_args: object, **_kwargs: object) -> None:
                    self.pid = 424243
                    self.stdout = pipe_stream2
                    self.returncode: int | None = None

            def supervisor_fails_first_then_recovers(**kwargs: object) -> object:
                supervisor_init_calls["count"] += 1
                if supervisor_init_calls["count"] == 1:
                    raise WORKER_QUAL.QualificationInterrupted(signal.SIGTERM)
                return RecordingSupervisor(**kwargs)

            peer2 = OBSERVER_QUAL.LoopbackObserverPeer()
            try:
                with (
                    mock.patch.object(OBSERVER_QUAL, "require_linux_supervision_primitives", return_value=None),
                    mock.patch.object(
                        OBSERVER_QUAL,
                        "inspect_proc_fds_and_maps_for_models",
                        return_value={"open_fd_count": 3, "model_fd_count": 0, "mapped_paths_checked": 1, "mapped_model_count": 0},
                    ),
                    mock.patch.object(OBSERVER_QUAL.subprocess, "Popen", FakePopen2),
                    mock.patch.object(OBSERVER_QUAL, "OwnedTracedObserver", side_effect=supervisor_fails_first_then_recovers),
                    mock.patch.object(OBSERVER_QUAL, "BoundedFifoTraceCapture", side_effect=make_recording_fifo),
                ):
                    with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                        OBSERVER_QUAL.run_observer_model_policy_phase(
                            node_binary=node_bin,
                            strace_binary=strace_bin,
                            pins=pins,
                            expected_version="0.8.29",
                            binary_info={"sha256": VALID_BINARY_SHA, "bytes": 10},
                            data_dir=data_dir,
                            observer_cwd=observer_cwd,
                            isolated_home=isolated_home,
                            genesis_path=genesis_path,
                            identity=identity,
                            staged_fixture=staged_fixture,
                            peer_server=peer2,
                            child_env={"PATH": "/usr/bin"},
                            trace_fifo_path=trace_fifo,
                            trace_summary_path=evidence_dir / "trace-summary-2.json",
                            redacted_log_path=evidence_dir / "observer-redacted-2.log",
                            redaction_rules=(),
                            ready_timeout_secs=1.0,
                            observation_secs=1.0,
                            sigterm_timeout_secs=1.0,
                            post_exit_settle_secs=0.0,
                        )
            finally:
                peer2.close(timeout_secs=3.0)
            self.assertEqual(len(created_supervisors), 1)
            self.assertTrue(created_supervisors[0].reaped)
            self.assertTrue(pipe_stream2.closed)
            self.assertFalse(created_captures[0].thread_alive)
            self.assertFalse(trace_fifo.exists())

            pipe_r3, pipe_w3 = os.pipe()
            pipe_stream3 = os.fdopen(pipe_r3, "rb", buffering=0)
            os.close(pipe_w3)
            created_supervisors.clear()
            created_captures.clear()

            class FakePopen3:
                def __init__(self, *_args: object, **_kwargs: object) -> None:
                    self.pid = 424244
                    self.stdout = pipe_stream3
                    self.returncode: int | None = None

            peer3 = OBSERVER_QUAL.LoopbackObserverPeer()
            try:
                with (
                    mock.patch.object(OBSERVER_QUAL, "require_linux_supervision_primitives", return_value=None),
                    mock.patch.object(
                        OBSERVER_QUAL,
                        "inspect_proc_fds_and_maps_for_models",
                        return_value={"open_fd_count": 3, "model_fd_count": 0, "mapped_paths_checked": 1, "mapped_model_count": 0},
                    ),
                    mock.patch.object(OBSERVER_QUAL.subprocess, "Popen", FakePopen3),
                    mock.patch.object(OBSERVER_QUAL, "OwnedTracedObserver", RecordingSupervisor),
                    mock.patch.object(OBSERVER_QUAL, "BoundedFifoTraceCapture", side_effect=make_recording_fifo),
                    mock.patch.object(
                        WORKER_QUAL,
                        "BoundedPipeLogCapture",
                        side_effect=OSError(errno.EMFILE, "pipe init failed"),
                    ),
                ):
                    with self.assertRaises(OSError):
                        OBSERVER_QUAL.run_observer_model_policy_phase(
                            node_binary=node_bin,
                            strace_binary=strace_bin,
                            pins=pins,
                            expected_version="0.8.29",
                            binary_info={"sha256": VALID_BINARY_SHA, "bytes": 10},
                            data_dir=data_dir,
                            observer_cwd=observer_cwd,
                            isolated_home=isolated_home,
                            genesis_path=genesis_path,
                            identity=identity,
                            staged_fixture=staged_fixture,
                            peer_server=peer3,
                            child_env={"PATH": "/usr/bin"},
                            trace_fifo_path=trace_fifo,
                            trace_summary_path=evidence_dir / "trace-summary-3.json",
                            redacted_log_path=evidence_dir / "observer-redacted-3.log",
                            redaction_rules=(),
                            ready_timeout_secs=1.0,
                            observation_secs=1.0,
                            sigterm_timeout_secs=1.0,
                            post_exit_settle_secs=0.0,
                        )
            finally:
                peer3.close(timeout_secs=3.0)
            self.assertEqual(len(created_supervisors), 1)
            self.assertTrue(created_supervisors[0].reaped)
            self.assertTrue(pipe_stream3.closed)
            self.assertFalse(created_captures[0].thread_alive)
            self.assertFalse(trace_fifo.exists())

            pipe_r4, pipe_w4 = os.pipe()
            pipe_stream4 = os.fdopen(pipe_r4, "rb", buffering=0)
            os.close(pipe_w4)
            created_captures.clear()

            class FakePopen4:
                def __init__(self, *_args: object, **_kwargs: object) -> None:
                    self.pid = 424245
                    self.stdout = pipe_stream4
                    self.returncode: int | None = None

            class InterruptingFinallySupervisor(RecordingSupervisor):
                def shutdown_and_reap(self, **_kwargs: object) -> object:
                    super().shutdown_and_reap(**_kwargs)
                    raise WORKER_QUAL.QualificationInterrupted(signal.SIGTERM)

            peer4 = OBSERVER_QUAL.LoopbackObserverPeer()
            try:
                with (
                    mock.patch.object(OBSERVER_QUAL, "require_linux_supervision_primitives", return_value=None),
                    mock.patch.object(
                        OBSERVER_QUAL,
                        "inspect_proc_fds_and_maps_for_models",
                        return_value={"open_fd_count": 3, "model_fd_count": 0, "mapped_paths_checked": 1, "mapped_model_count": 0},
                    ),
                    mock.patch.object(OBSERVER_QUAL.subprocess, "Popen", FakePopen4),
                    mock.patch.object(OBSERVER_QUAL, "OwnedTracedObserver", InterruptingFinallySupervisor),
                    mock.patch.object(OBSERVER_QUAL, "BoundedFifoTraceCapture", side_effect=make_recording_fifo),
                    mock.patch.object(
                        OBSERVER_QUAL,
                        "wait_for_observer_ready",
                        side_effect=WORKER_QUAL.QualificationError("prior startup failure"),
                    ),
                ):
                    with self.assertRaises(WORKER_QUAL.QualificationInterrupted):
                        OBSERVER_QUAL.run_observer_model_policy_phase(
                            node_binary=node_bin,
                            strace_binary=strace_bin,
                            pins=pins,
                            expected_version="0.8.29",
                            binary_info={"sha256": VALID_BINARY_SHA, "bytes": 10},
                            data_dir=data_dir,
                            observer_cwd=observer_cwd,
                            isolated_home=isolated_home,
                            genesis_path=genesis_path,
                            identity=identity,
                            staged_fixture=staged_fixture,
                            peer_server=peer4,
                            child_env={"PATH": "/usr/bin"},
                            trace_fifo_path=trace_fifo,
                            trace_summary_path=evidence_dir / "trace-summary-4.json",
                            redacted_log_path=evidence_dir / "observer-redacted-4.log",
                            redaction_rules=(),
                            ready_timeout_secs=1.0,
                            observation_secs=1.0,
                            sigterm_timeout_secs=1.0,
                            post_exit_settle_secs=0.0,
                        )
            finally:
                peer4.close(timeout_secs=3.0)
            self.assertEqual(len(created_captures), 1)
            self.assertFalse(created_captures[0].thread_alive)
            self.assertFalse(trace_fifo.exists())

            orig_term_phase = signal.getsignal(signal.SIGTERM)
            orig_int_phase = signal.getsignal(signal.SIGINT)
            orig_fifo_init = OBSERVER_QUAL.BoundedFifoTraceCapture.__init__
            orig_log_init = WORKER_QUAL.BoundedPipeLogCapture.__init__

            for signal_stage, summary_name, log_name in (
                ("fifo_init", "trace-summary-5.json", "observer-redacted-5.log"),
                ("log_init", "trace-summary-6.json", "observer-redacted-6.log"),
            ):
                with self.subTest(deferred_signal_stage=signal_stage):
                    stage_pipe_r, stage_pipe_w = os.pipe()
                    stage_pipe_stream = os.fdopen(stage_pipe_r, "rb", buffering=0)
                    stage_pipe_w_box: dict[str, int | None] = {"fd": stage_pipe_w}
                    created_supervisors.clear()
                    fifo_instances: list[object] = []
                    fifo_alive_at_signal: list[bool] = []
                    log_instances: list[object] = []
                    log_alive_at_signal: list[bool] = []

                    class StageFakePopen:
                        def __init__(self, *_args: object, **_kwargs: object) -> None:
                            self.pid = 424246
                            self.stdout = stage_pipe_stream
                            self.returncode: int | None = None

                    class ClosingPipeSupervisor(RecordingSupervisor):
                        def shutdown_and_reap(self, **_kwargs: object) -> object:
                            fd_to_close = stage_pipe_w_box["fd"]
                            if fd_to_close is not None:
                                stage_pipe_w_box["fd"] = None
                                os.close(fd_to_close)
                            return super().shutdown_and_reap(**_kwargs)

                    def wrapped_fifo_init(self_cap: object, *args: object, **kwargs: object) -> None:
                        orig_fifo_init(self_cap, *args, **kwargs)
                        fifo_instances.append(self_cap)
                        if signal_stage == "fifo_init":
                            fifo_alive_at_signal.append(self_cap.thread_alive)
                            os.kill(os.getpid(), signal.SIGTERM)

                    def wrapped_log_init(self_log: object, *args: object, **kwargs: object) -> None:
                        orig_log_init(self_log, *args, **kwargs)
                        log_instances.append(self_log)
                        if signal_stage == "log_init":
                            log_alive_at_signal.append(self_log._thread.is_alive())
                            os.kill(os.getpid(), signal.SIGTERM)

                    stage_peer = OBSERVER_QUAL.LoopbackObserverPeer()
                    try:
                        with WORKER_QUAL.TerminationSignalGuard() as phase_signal_guard:
                            with (
                                mock.patch.object(
                                    OBSERVER_QUAL,
                                    "require_linux_supervision_primitives",
                                    return_value=None,
                                ),
                                mock.patch.object(
                                    OBSERVER_QUAL,
                                    "inspect_proc_fds_and_maps_for_models",
                                    return_value={
                                        "open_fd_count": 3,
                                        "model_fd_count": 0,
                                        "mapped_paths_checked": 1,
                                        "mapped_model_count": 0,
                                    },
                                ),
                                mock.patch.object(OBSERVER_QUAL.subprocess, "Popen", StageFakePopen),
                                mock.patch.object(OBSERVER_QUAL, "OwnedTracedObserver", ClosingPipeSupervisor),
                                mock.patch.object(
                                    OBSERVER_QUAL.BoundedFifoTraceCapture,
                                    "__init__",
                                    wrapped_fifo_init,
                                ),
                                mock.patch.object(
                                    WORKER_QUAL.BoundedPipeLogCapture,
                                    "__init__",
                                    wrapped_log_init,
                                ),
                                mock.patch.object(
                                    OBSERVER_QUAL,
                                    "wait_for_observer_ready",
                                    side_effect=AssertionError(
                                        "must not enter ready wait after deferred startup SIGTERM"
                                    ),
                                ),
                            ):
                                with self.assertRaises(WORKER_QUAL.QualificationInterrupted) as exc_ctx:
                                    OBSERVER_QUAL.run_observer_model_policy_phase(
                                        node_binary=node_bin,
                                        strace_binary=strace_bin,
                                        pins=pins,
                                        expected_version="0.8.29",
                                        binary_info={"sha256": VALID_BINARY_SHA, "bytes": 10},
                                        data_dir=data_dir,
                                        observer_cwd=observer_cwd,
                                        isolated_home=isolated_home,
                                        genesis_path=genesis_path,
                                        identity=identity,
                                        staged_fixture=staged_fixture,
                                        peer_server=stage_peer,
                                        child_env={"PATH": "/usr/bin"},
                                        trace_fifo_path=trace_fifo,
                                        trace_summary_path=evidence_dir / summary_name,
                                        redacted_log_path=evidence_dir / log_name,
                                        redaction_rules=(),
                                        ready_timeout_secs=1.0,
                                        observation_secs=1.0,
                                        sigterm_timeout_secs=1.0,
                                        post_exit_settle_secs=0.0,
                                        signal_guard=phase_signal_guard,
                                    )
                            self.assertEqual(exc_ctx.exception.signum, signal.SIGTERM)
                            self.assertEqual(phase_signal_guard.received_signal, signal.SIGTERM)
                    finally:
                        remaining_w = stage_pipe_w_box["fd"]
                        if remaining_w is not None:
                            stage_pipe_w_box["fd"] = None
                            os.close(remaining_w)
                        stage_peer.close(timeout_secs=3.0)

                    self.assertEqual(len(created_supervisors), 1)
                    self.assertTrue(created_supervisors[0].reaped)
                    self.assertEqual(len(fifo_instances), 1)
                    self.assertFalse(fifo_instances[0].thread_alive)
                    self.assertTrue(fifo_instances[0]._closed)
                    self.assertEqual(len(log_instances), 1)
                    self.assertFalse(log_instances[0]._thread.is_alive())
                    self.assertTrue(log_instances[0]._closed)
                    self.assertTrue(stage_pipe_stream.closed)
                    self.assertFalse(trace_fifo.exists())
                    if signal_stage == "fifo_init":
                        self.assertEqual(fifo_alive_at_signal, [True])
                    else:
                        self.assertEqual(log_alive_at_signal, [True])
                    self.assertEqual(signal.getsignal(signal.SIGTERM), orig_term_phase)
                    self.assertEqual(signal.getsignal(signal.SIGINT), orig_int_phase)

    def test_main_end_to_end_contracts_privacy_cleanup_and_signals(self) -> None:
        orig_term = signal.getsignal(signal.SIGTERM)
        orig_int = signal.getsignal(signal.SIGINT)
        model_bytes = b"observer-policy-main-fixture-bytes" * 8
        model_sha = hashlib.sha256(model_bytes).hexdigest()

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            write_synthetic_repo(
                repo,
                {
                    "version": "0.8.29",
                    "manifest_bytes": len(model_bytes),
                    "manifest_sha256": model_sha,
                    "main_rs": "\n".join(
                        (
                            WORKER_QUAL.MODEL_PREPARED_SOURCE_FORMAT,
                            *WORKER_QUAL.RUN1_REQUIRED_LOG_MARKERS,
                            *WORKER_QUAL.RUN2_REQUIRED_LOG_MARKERS,
                            *OBSERVER_QUAL.OBSERVER_REQUIRED_LOG_MARKERS,
                        )
                    ) + "\n",
                },
            )
            model_dir = root / "models"
            model_dir.mkdir()
            model_path = model_dir / "llama-2-7b-chat.Q4_K_M.gguf"
            model_path.write_bytes(model_bytes)

            fake_node = root / "arc-node"
            fake_node.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            os.chmod(fake_node, 0o755)
            fake_strace = root / "strace"
            fake_strace.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            os.chmod(fake_strace, 0o755)

            private_ok = root / "private-ok"
            private_ok.mkdir(mode=0o700)
            keyfile = private_ok / "observer-id.json"
            write_keyfile(keyfile)
            out_ok = root / "evidence-ok"

            clean_env = {"PATH": os.environ.get("PATH", "/usr/bin")}

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "darwin"),
            ):
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "Linux-only"):
                    OBSERVER_QUAL.main(
                        [
                            "--repo-root",
                            str(repo),
                            "--node-binary",
                            str(fake_node),
                            "--validator-key-file",
                            str(keyfile),
                            "--model",
                            str(model_path),
                            "--output-dir",
                            str(out_ok),
                            "--private-dir",
                            str(private_ok),
                            "--candidate-commit",
                            VALID_COMMIT,
                        ]
                    )

            with (
                mock.patch.dict(os.environ, {**clean_env, "ARC_COMMUNITY_RPC_URLS": "https://x"}, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
            ):
                with self.assertRaisesRegex(WORKER_QUAL.QualificationError, "ARC_\\*"):
                    OBSERVER_QUAL.main(
                        [
                            "--repo-root",
                            str(repo),
                            "--node-binary",
                            str(fake_node),
                            "--validator-key-file",
                            str(keyfile),
                            "--model",
                            str(model_path),
                            "--output-dir",
                            str(out_ok),
                            "--private-dir",
                            str(private_ok),
                            "--candidate-commit",
                            VALID_COMMIT,
                        ]
                    )

            def fake_phase_ok(**kwargs: object) -> tuple[dict[str, object], dict[str, object], dict[str, object]]:
                self.assertIsInstance(kwargs["signal_guard"], WORKER_QUAL.TerminationSignalGuard)
                redacted_log_path = kwargs["redacted_log_path"]
                assert isinstance(redacted_log_path, Path)
                redacted_log_path.write_text("observer clean log\n", encoding="utf-8")
                return (
                    {
                        "forced_kill": False,
                        "signaled_verified_child_only": True,
                        "reaped_cleanly": True,
                        "exit_code": 0,
                        "inference_executed": False,
                        "post_exit_state_unchanged": True,
                    },
                    {"retained_redacted_bytes": 19, "overflowed": False},
                    {
                        "model_access_count": 0,
                        "stream_eof": True,
                        "read_error": None,
                        "overflowed": False,
                        "malformed_line_count": 0,
                        "truncated_line_count": 0,
                        "truncated_string_count": 0,
                        "pending_unfinished_count": 0,
                        "unfinished_mismatch_count": 0,
                        "ambiguous_unprefixed_event_count": 0,
                        "unclosed_pid_count": 0,
                        "sigterm_observed": True,
                        "execve_target_matched": True,
                        "unexpected_execve_count": 0,
                    },
                )

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=fake_phase_ok,
                ),
            ):
                rc = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_ok),
                        "--private-dir",
                        str(private_ok),
                        "--candidate-commit",
                        VALID_COMMIT,
                        "--expected-version",
                        "0.8.29",
                    ]
                )
            self.assertEqual(rc, 0)
            summary = json.loads((out_ok / "summary.json").read_text(encoding="utf-8"))
            self.assertEqual(summary["schema"], OBSERVER_QUAL.OBSERVER_QUALIFICATION_SCHEMA)
            self.assertEqual(summary["candidate_version"], "0.8.29")
            self.assertIs(summary["pass"], True)
            self.assertIs(summary["inference_executed"], False)
            self.assertEqual(summary["trace"]["model_access_count"], 0)
            self.assertEqual(summary["peer_traffic"]["forbidden_request_count"], 0)
            self.assertIs(summary["privacy"]["redacted_no_raw_traces_or_private_paths"], True)
            self.assertIn("100 connected operators", summary["scope_note"])

            private_leak = root / "private-leak"
            private_leak.mkdir(mode=0o700)
            keyfile_leak = private_leak / "observer-id.json"
            write_keyfile(keyfile_leak)
            out_leak = root / "evidence-leak"

            def fake_phase_leaks_private_path(**kwargs: object) -> tuple[dict[str, object], dict[str, object], dict[str, object]]:
                redacted_log_path = kwargs["redacted_log_path"]
                assert isinstance(redacted_log_path, Path)
                redacted_log_path.write_text(f"leaked {private_leak}/home\n", encoding="utf-8")
                return fake_phase_ok(**{**kwargs, "redacted_log_path": root / "discard.log"})

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=fake_phase_leaks_private_path,
                ),
            ):
                rc_leak = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile_leak),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_leak),
                        "--private-dir",
                        str(private_leak),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_leak, 1)
            self.assertFalse((out_leak / "observer-redacted.log").exists())
            self.assertEqual(sorted(p.name for p in out_leak.iterdir()), ["summary.json"])
            leak_summary = json.loads((out_leak / "summary.json").read_text(encoding="utf-8"))
            self.assertIs(leak_summary["pass"], False)
            self.assertIs(leak_summary["privacy"]["redacted_no_raw_traces_or_private_paths"], False)
            self.assertIs(leak_summary["privacy"]["purged_unsafe_artifacts"], True)
            OBSERVER_QUAL.assert_evidence_privacy_and_bounds(
                evidence_dir=out_leak,
                forbidden_secrets=(VALID_SECRET,),
                forbidden_paths=(str(private_leak), str(keyfile_leak)),
            )

            ext_key_dir = root / "external-keys"
            ext_key_dir.mkdir(mode=0o700)
            ext_keyfile = ext_key_dir / "external-validator-key.json"
            write_keyfile(ext_keyfile)
            private_ext = root / "private-ext"
            private_ext.mkdir(mode=0o700)
            out_ext = root / "evidence-ext"

            def fake_phase_leaks_external_keyfile(**kwargs: object) -> tuple[dict[str, object], dict[str, object], dict[str, object]]:
                redacted_log_path = kwargs["redacted_log_path"]
                assert isinstance(redacted_log_path, Path)
                redacted_log_path.write_text(f"leaked {ext_keyfile}\n", encoding="utf-8")
                return fake_phase_ok(**{**kwargs, "redacted_log_path": root / "discard-ext.log"})

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=fake_phase_leaks_external_keyfile,
                ),
            ):
                rc_ext = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(ext_keyfile),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_ext),
                        "--private-dir",
                        str(private_ext),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_ext, 1)
            self.assertFalse((out_ext / "observer-redacted.log").exists())
            self.assertEqual(sorted(p.name for p in out_ext.iterdir()), ["summary.json"])

            private_double_fail = root / "private-double-fail"
            private_double_fail.mkdir(mode=0o700)
            keyfile_double = private_double_fail / "observer-id.json"
            write_keyfile(keyfile_double)
            out_double = root / "evidence-double"
            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=fake_phase_ok,
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "assert_evidence_privacy_and_bounds",
                    side_effect=WORKER_QUAL.QualificationError("persistent privacy failure"),
                ),
            ):
                rc_double = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile_double),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_double),
                        "--private-dir",
                        str(private_double_fail),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_double, 1)
            self.assertEqual(list(out_double.iterdir()), [])

            private_cleanup = root / "private-cleanup"
            private_cleanup.mkdir(mode=0o700)
            keyfile_cleanup = private_cleanup / "observer-id.json"
            write_keyfile(keyfile_cleanup)
            out_cleanup = root / "evidence-cleanup"
            real_close = OBSERVER_QUAL.LoopbackObserverPeer.close

            def failing_close(self_peer: object, timeout_secs: float = 5.0) -> None:
                real_close(self_peer, timeout_secs=timeout_secs)
                raise WORKER_QUAL.QualificationError("simulated lingering peer handler")

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=fake_phase_ok,
                ),
                mock.patch.object(
                    OBSERVER_QUAL.LoopbackObserverPeer,
                    "close",
                    autospec=True,
                    side_effect=failing_close,
                ),
            ):
                rc_cleanup = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile_cleanup),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_cleanup),
                        "--private-dir",
                        str(private_cleanup),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_cleanup, 1)
            cleanup_summary = json.loads((out_cleanup / "summary.json").read_text(encoding="utf-8"))
            self.assertIs(cleanup_summary["pass"], False)
            self.assertIn("lingering peer handler", cleanup_summary["cleanup_errors"][0])

            private_sig = root / "private-sig"
            private_sig.mkdir(mode=0o700)
            keyfile_sig = private_sig / "observer-id.json"
            write_keyfile(keyfile_sig)
            out_sig = root / "evidence-sig"

            def interrupt_phase(**_kwargs: object) -> object:
                os.kill(os.getpid(), signal.SIGTERM)
                raise AssertionError("unreachable")

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=interrupt_phase,
                ),
            ):
                rc_sig = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile_sig),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_sig),
                        "--private-dir",
                        str(private_sig),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_sig, 128 + signal.SIGTERM)
            sig_summary = json.loads((out_sig / "summary.json").read_text(encoding="utf-8"))
            self.assertIs(sig_summary["pass"], False)
            self.assertIs(sig_summary["interrupted"], True)
            self.assertEqual(sig_summary["interrupted_signal"], "SIGTERM")
            self.assertEqual(signal.getsignal(signal.SIGTERM), orig_term)
            self.assertEqual(signal.getsignal(signal.SIGINT), orig_int)

            private_fin_sig = root / "private-fin-sig"
            private_fin_sig.mkdir(mode=0o700)
            keyfile_fin_sig = private_fin_sig / "observer-id.json"
            write_keyfile(keyfile_fin_sig)
            out_fin_sig = root / "evidence-fin-sig"
            fin_close_calls = {"count": 0}

            def interrupting_close_once(self_peer: object, timeout_secs: float = 5.0) -> None:
                fin_close_calls["count"] += 1
                if fin_close_calls["count"] == 1:
                    raise WORKER_QUAL.QualificationInterrupted(signal.SIGTERM)
                real_close(self_peer, timeout_secs=timeout_secs)

            def fake_phase_leaks_then_finally_interrupts(
                **kwargs: object,
            ) -> tuple[dict[str, object], dict[str, object], dict[str, object]]:
                redacted_log_path = kwargs["redacted_log_path"]
                assert isinstance(redacted_log_path, Path)
                redacted_log_path.write_text(f"leaked {private_fin_sig}/secret\n", encoding="utf-8")
                return fake_phase_ok(**{**kwargs, "redacted_log_path": root / "discard-fin.log"})

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=fake_phase_leaks_then_finally_interrupts,
                ),
                mock.patch.object(
                    OBSERVER_QUAL.LoopbackObserverPeer,
                    "close",
                    autospec=True,
                    side_effect=interrupting_close_once,
                ),
            ):
                rc_fin_sig = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile_fin_sig),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_fin_sig),
                        "--private-dir",
                        str(private_fin_sig),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_fin_sig, 1)
            self.assertEqual(fin_close_calls["count"], 2)
            self.assertFalse((out_fin_sig / "observer-redacted.log").exists())
            self.assertEqual(sorted(p.name for p in out_fin_sig.iterdir()), ["summary.json"])
            fin_sig_summary = json.loads((out_fin_sig / "summary.json").read_text(encoding="utf-8"))
            self.assertIs(fin_sig_summary["pass"], False)
            self.assertIs(fin_sig_summary["privacy"]["purged_unsafe_artifacts"], True)
            self.assertEqual(signal.getsignal(signal.SIGTERM), orig_term)
            self.assertEqual(signal.getsignal(signal.SIGINT), orig_int)

            private_peer_sig = root / "private-peer-sig"
            private_peer_sig.mkdir(mode=0o700)
            keyfile_peer_sig = private_peer_sig / "observer-id.json"
            write_keyfile(keyfile_peer_sig)
            out_peer_sig = root / "evidence-peer-sig"
            orig_peer_init = OBSERVER_QUAL.LoopbackObserverPeer.__init__
            created_peers: list[object] = []
            peer_alive_at_signal: list[bool] = []

            def signal_inside_peer_init(self_peer: object, *args: object, **kwargs: object) -> None:
                orig_peer_init(self_peer, *args, **kwargs)
                created_peers.append(self_peer)
                peer_alive_at_signal.append(self_peer._thread.is_alive())
                os.kill(os.getpid(), signal.SIGTERM)

            with (
                mock.patch.dict(os.environ, clean_env, clear=True),
                mock.patch.object(OBSERVER_QUAL.sys, "platform", "linux"),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "resolve_strace_binary",
                    return_value=(fake_strace, "strace -- version 6.8"),
                ),
                mock.patch.object(
                    OBSERVER_QUAL.LoopbackObserverPeer,
                    "__init__",
                    signal_inside_peer_init,
                ),
                mock.patch.object(
                    OBSERVER_QUAL,
                    "run_observer_model_policy_phase",
                    side_effect=AssertionError(
                        "must not start observer phase after deferred peer init SIGTERM"
                    ),
                ),
            ):
                rc_peer_sig = OBSERVER_QUAL.main(
                    [
                        "--repo-root",
                        str(repo),
                        "--node-binary",
                        str(fake_node),
                        "--validator-key-file",
                        str(keyfile_peer_sig),
                        "--model",
                        str(model_path),
                        "--output-dir",
                        str(out_peer_sig),
                        "--private-dir",
                        str(private_peer_sig),
                        "--candidate-commit",
                        VALID_COMMIT,
                    ]
                )
            self.assertEqual(rc_peer_sig, 128 + signal.SIGTERM)
            self.assertEqual(len(created_peers), 1)
            self.assertEqual(peer_alive_at_signal, [True])
            self.assertFalse(created_peers[0]._thread.is_alive())
            self.assertTrue(created_peers[0]._closed)
            WORKER_QUAL.verify_loopback_port_released(created_peers[0].port, timeout_secs=2.0)
            peer_sig_summary = json.loads((out_peer_sig / "summary.json").read_text(encoding="utf-8"))
            self.assertIs(peer_sig_summary["pass"], False)
            self.assertIs(peer_sig_summary["interrupted"], True)
            self.assertEqual(peer_sig_summary["interrupted_signal"], "SIGTERM")
            self.assertNotIn("cleanup_errors", peer_sig_summary)
            self.assertEqual(signal.getsignal(signal.SIGTERM), orig_term)
            self.assertEqual(signal.getsignal(signal.SIGINT), orig_int)

    def test_linux_candidate_workflow_observer_model_policy_contract_and_static_hygiene(self) -> None:
        script_suites = (REPO_ROOT / "scripts/ci/run-script-suites.sh").read_text(encoding="utf-8")
        self.assertIn(
            'run_unittest "qualification: observer model isolation guards" scripts/qualification/tests/test_observer_model_policy.py',
            script_suites,
            "Run observer isolation regressions in the standard CI script suites",
        )
        workflow_path = REPO_ROOT / ".github" / "workflows" / "linux-candidate.yml"
        text = workflow_path.read_text(encoding="utf-8")

        jobs_match = re.search(r"^jobs:\n(.*)$", text, flags=re.MULTILINE | re.DOTALL)
        self.assertIsNotNone(jobs_match)
        jobs_body = jobs_match.group(1)

        job_blocks: dict[str, str] = {}
        current_name: str | None = None
        current_lines: list[str] = []
        for line in jobs_body.splitlines():
            top_job = re.match(r"^  ([a-z0-9-]+):\s*$", line)
            if top_job:
                if current_name is not None:
                    job_blocks[current_name] = "\n".join(current_lines)
                current_name = top_job.group(1)
                current_lines = []
            elif current_name is not None:
                current_lines.append(line)
        if current_name is not None:
            job_blocks[current_name] = "\n".join(current_lines)

        ws_block = job_blocks["worker-startup"]
        self.assertIn("scripts/qualification/tests/test_worker_startup_qualification.py", ws_block)
        self.assertIn("scripts/qualification/tests/test_observer_model_policy.py", ws_block)
        self.assertIn("command -v strace", ws_block)
        self.assertNotIn("strace -V | head", ws_block)
        self.assertIn('strace_version_output="$(strace -V)"', ws_block)
        self.assertIn("OBSERVER_EVIDENCE_DIR", ws_block)
        self.assertIn("OBSERVER_PRIVATE_DIR", ws_block)
        self.assertIn('rm -rf "$MODEL_DIR" "$PRIVATE_DIR" "$OBSERVER_PRIVATE_DIR"', ws_block)
        self.assertIn("iptables -I OUTPUT", ws_block)
        self.assertIn("iptables -C OUTPUT", ws_block)
        self.assertNotIn("iptables -D", ws_block)

        worker_idx = ws_block.rindex("scripts/qualification/qualify_worker_startup.py")
        worker_check_idx = ws_block.index('"$EVIDENCE_DIR/summary.json"')
        observer_idx = ws_block.index("scripts/qualification/qualify_observer_model_policy.py")
        observer_check_idx = ws_block.index('"$OBSERVER_EVIDENCE_DIR/summary.json"')
        self.assertLess(worker_idx, worker_check_idx)
        self.assertLess(worker_check_idx, observer_idx)
        self.assertLess(observer_idx, observer_check_idx)

        self.assertIn("--expected-version", ws_block)
        self.assertIn("arc.qualification.observer-model-policy.v1", ws_block)
        self.assertIn("model_access_count", ws_block)
        self.assertIn("read_error", ws_block)
        self.assertIn("malformed_line_count", ws_block)
        self.assertIn("ambiguous_unprefixed_event_count", ws_block)
        self.assertIn("unclosed_pid_count", ws_block)
        self.assertIn("sigterm_observed", ws_block)
        self.assertIn("forbidden_request_count", ws_block)
        self.assertIn("forced_kill", ws_block)
        self.assertIn("inference_executed", ws_block)

        upload_section = ws_block.split("actions/upload-artifact", 1)[1]
        self.assertIn("worker-startup-evidence/", upload_section)
        self.assertIn("observer-model-policy-evidence/", upload_section)
        self.assertNotIn("worker-startup-model", upload_section)
        self.assertNotIn("worker-startup-private", upload_section)
        self.assertNotIn("observer-model-policy-private", upload_section)

        upload_steps = [
            step
            for step in re.split(r"^      - name:", ws_block, flags=re.MULTILINE)
            if "actions/upload-artifact" in step
        ]
        self.assertEqual(len(upload_steps), 2)
        self.assertNotIn("observer-model-policy-evidence/", upload_steps[0])
        self.assertIn("observer-model-policy-evidence/", upload_steps[1])
        self.assertIn(
            "if: ${{ always() && steps.startup_qualification.outputs.observer_evidence_verified == 'true' }}",
            upload_steps[1],
        )
        self.assertIn("if-no-files-found: error", upload_steps[1])
        verified_idx = ws_block.index("printf 'observer_evidence_verified=true")
        self.assertLess(observer_check_idx, verified_idx)
        self.assertLess(ws_block.index("observer model-policy privacy check failed"), verified_idx)

        for source_path in (OBSERVER_SOURCE, Path(__file__).resolve()):
            source_text = source_path.read_text(encoding="utf-8")
            tree = ast.parse(source_text, filename=str(source_path))
            for node in ast.walk(tree):
                if isinstance(node, ast.ExceptHandler):
                    self.assertIsNotNone(
                        node.type,
                        f"bare except forbidden in {source_path.name}:{node.lineno}",
                    )
                    if isinstance(node.type, ast.Name):
                        self.assertNotIn(
                            node.type.id,
                            ("Exception", "BaseException"),
                            f"broad except {node.type.id} forbidden in {source_path.name}:{node.lineno}",
                        )
                    elif isinstance(node.type, ast.Tuple):
                        for elt in node.type.elts:
                            if isinstance(elt, ast.Name):
                                self.assertNotIn(
                                    elt.id,
                                    ("Exception", "BaseException"),
                                    f"broad except {elt.id} forbidden in {source_path.name}:{node.lineno}",
                                )
                if isinstance(node, ast.Attribute) and node.attr == "Timer":
                    self.fail(f"detached threading.Timer forbidden in {source_path.name}:{node.lineno}")
                if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
                    self.assertIsNone(
                        ast.get_docstring(node, clean=False),
                        f"docstring forbidden in {source_path.name}",
                    )
            for tok in tokenize.generate_tokens(io.StringIO(source_text).readline):
                if tok.type == tokenize.COMMENT:
                    if tok.start == (1, 0) and tok.string.startswith("#!"):
                        continue
                    self.fail(f"code comment forbidden in {source_path.name}:{tok.start[0]}")


if __name__ == "__main__":
    unittest.main()
