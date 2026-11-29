#!/usr/bin/env python3

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile
import textwrap
import time
from typing import Any
import unittest
from unittest import mock

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parents[2]
HELPER_PATH = REPO_ROOT / "scripts" / "release" / "headless-node-smoke.py"
WORKFLOWS_DIR = REPO_ROOT / ".github" / "workflows"

SPEC = importlib.util.spec_from_file_location("headless_node_smoke", HELPER_PATH)
assert SPEC is not None and SPEC.loader is not None
SMOKE = importlib.util.module_from_spec(SPEC)
sys.modules["headless_node_smoke"] = SMOKE
SPEC.loader.exec_module(SMOKE)

RUN_KEY_RE = re.compile(r"^([ \t]*)(?:-[ \t]+)?run:[ \t]*(.*)$")
BLOCK_SCALAR_HEADER_RE = re.compile(r"^[|>](?:[+-]|[1-9]|[+-][1-9]|[1-9][+-])?$")
TASKKILL_WORD_RE = re.compile(
    r"(?<![A-Za-z0-9_])taskkill(?:\.exe)?(?![A-Za-z0-9_])",
    re.IGNORECASE,
)
TOKEN_SPLIT_RE = re.compile(r"[ \t\r\n;|&()<>,:]+")
PATH_SPLIT_RE = re.compile(r"[/\\]")
QUOTE_ESCAPE_STRIP_RE = re.compile(r"""['"\\]""")
EXACT_TASKKILL_RE = re.compile(r"^taskkill(?:\.exe)?$", re.IGNORECASE)

SLEEPER_READY_CODE = (
    "from pathlib import Path\n"
    "import sys, time\n"
    "Path(sys.argv[1]).write_text('ready', encoding='utf-8')\n"
    "time.sleep(300)\n"
)

SIGTERM_IGNORING_SLEEPER_CODE = (
    "from pathlib import Path\n"
    "import signal, sys, time\n"
    "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
    "Path(sys.argv[1]).write_text('ready', encoding='utf-8')\n"
    "time.sleep(300)\n"
)


def indent_width(line: str) -> int:
    return len(line) - len(line.lstrip(" \t"))


def extract_workflow_run_blocks(workflow_text: str) -> list[tuple[int, str]]:
    lines = workflow_text.replace("\r\n", "\n").splitlines()
    blocks: list[tuple[int, str]] = []
    index = 0
    while index < len(lines):
        line = lines[index]
        match = RUN_KEY_RE.match(line)
        if match is None:
            index += 1
            continue
        key_indent = len(match.group(1))
        if line.lstrip(" \t").startswith("-"):
            key_indent += line.lstrip(" \t").index("run:")
        inline_value = match.group(2).strip()
        start_line = index + 1
        index += 1
        if BLOCK_SCALAR_HEADER_RE.fullmatch(inline_value):
            body_lines: list[str] = []
            while index < len(lines):
                candidate = lines[index]
                if candidate.strip() == "":
                    body_lines.append("")
                    index += 1
                    continue
                if indent_width(candidate) <= key_indent:
                    break
                body_lines.append(candidate)
                index += 1
            blocks.append((start_line, textwrap.dedent("\n".join(body_lines))))
        else:
            scalar_lines = [inline_value]
            while index < len(lines):
                candidate = lines[index]
                if candidate.strip() == "":
                    break
                if indent_width(candidate) <= key_indent:
                    break
                scalar_lines.append(candidate.strip())
                index += 1
            blocks.append((start_line, "\n".join(scalar_lines)))
    return blocks


def token_invokes_taskkill(token: str) -> bool:
    parts = [token]
    if "=" in token:
        parts.extend(token.split("="))
    for part in parts:
        cleaned = part.strip()
        if not cleaned:
            continue
        dequoted_whole = QUOTE_ESCAPE_STRIP_RE.sub("", cleaned)
        if EXACT_TASKKILL_RE.fullmatch(dequoted_whole):
            return True
        stripped_outer = cleaned.strip("'\"")
        basename = PATH_SPLIT_RE.split(stripped_outer)[-1]
        dequoted_basename = QUOTE_ESCAPE_STRIP_RE.sub("", basename)
        if EXACT_TASKKILL_RE.fullmatch(dequoted_basename):
            return True
    return False


def text_contains_taskkill(text: str) -> bool:
    normalized = text.replace("\r\n", "\n")
    collapsed = re.sub(r"(?:\\|`)\n", "", normalized)
    if TASKKILL_WORD_RE.search(collapsed) is not None:
        return True
    for token in TOKEN_SPLIT_RE.split(collapsed):
        if token and token_invokes_taskkill(token):
            return True
    return False


def find_taskkill_violations_in_workflow_text(
    workflow_text: str,
    label: str,
) -> list[str]:
    violations: list[str] = []
    for start_line, block_text in extract_workflow_run_blocks(workflow_text):
        if text_contains_taskkill(block_text):
            violations.append(
                f"{label}:{start_line}: forbidden taskkill reference in workflow run block"
            )
    if not violations and text_contains_taskkill(workflow_text):
        violations.append(
            f"{label}: forbidden taskkill reference in workflow definition"
        )
    return violations


def find_workflow_taskkill_violations(workflows_dir: Path) -> list[str]:
    workflow_files = sorted(
        list(workflows_dir.glob("*.yml")) + list(workflows_dir.glob("*.yaml"))
    )
    if not workflow_files:
        raise AssertionError(f"no workflow files found under {workflows_dir}")
    violations: list[str] = []
    for path in workflow_files:
        content = path.read_text(encoding="utf-8")
        violations.extend(find_taskkill_violations_in_workflow_text(content, path.name))
    return violations


def allocate_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def write_fake_cli(path: Path, version: str) -> Path:
    code = (
        "import sys\n"
        "if sys.argv[1:] == ['--version']:\n"
        f"    print('arc {version}')\n"
        "    raise SystemExit(0)\n"
        "raise SystemExit(2)\n"
    )
    path.write_text(code, encoding="utf-8")
    return path


def write_fake_node(
    path: Path,
    *,
    version: str,
    mode: str,
    health_http_status: int = 200,
    health_status_field: str = "degraded",
    ignore_sigterm: bool = False,
) -> Path:
    body_json = json.dumps({"status": health_status_field})
    code = f"""\
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import signal
import stat
import sys

if sys.argv[1:] == ["--version"]:
    print("arc-node {version}")
    raise SystemExit(0)

if {ignore_sigterm!r} and hasattr(signal, "SIGTERM"):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)

args = sys.argv[1:]
parsed = {{}}
has_no_community = False
index = 0
while index < len(args):
    flag = args[index]
    if flag == "--no-community":
        has_no_community = True
        index += 1
    else:
        parsed[flag] = args[index + 1]
        index += 2

if not has_no_community or parsed.get("--eth-rpc-port") != "0":
    sys.stderr.write("missing required headless smoke flags\\n")
    sys.stderr.flush()
    raise SystemExit(11)

genesis_file = Path(parsed["--genesis"])
if not genesis_file.is_file():
    sys.stderr.write("missing genesis file\\n")
    sys.stderr.flush()
    raise SystemExit(12)

data_dir = Path(parsed["--data-dir"])
data_dir.mkdir(parents=True, exist_ok=True)
readonly_marker = data_dir / "state.readonly"
readonly_marker.write_text("isolated-smoke-state", encoding="utf-8")
os.chmod(readonly_marker, stat.S_IREAD)

if {mode!r} == "early_exit":
    sys.stderr.write("simulated fatal node startup diagnostic\\n")
    sys.stderr.flush()
    raise SystemExit(42)

host, raw_port = parsed["--rpc"].rsplit(":", 1)
port = int(raw_port)
payload = {body_json!r}.encode("utf-8")


class SmokeHTTPServer(HTTPServer):
    allow_reuse_address = os.name != "nt"


class HealthHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/health":
            self.send_response(404)
            self.end_headers()
            return
        self.send_response({health_http_status!r})
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, format, *args):
        sys.stderr.write((format % args) + "\\n")
        sys.stderr.flush()


server = SmokeHTTPServer((host, port), HealthHandler)
server.serve_forever(poll_interval=0.05)
"""
    path.write_text(code, encoding="utf-8")
    return path


class FakeEscalatingProcess:
    def __init__(self, *, exit_after_kill: bool, kill_returncode: int = -9) -> None:
        self.pid = 424242
        self.returncode: int | None = None
        self.exit_after_kill = exit_after_kill
        self.kill_returncode = kill_returncode
        self.events: list[tuple[str, float | None]] = []
        self._killed = False

    def poll(self) -> int | None:
        return self.returncode

    def terminate(self) -> None:
        self.events.append(("terminate", None))

    def kill(self) -> None:
        self.events.append(("kill", None))
        self._killed = True
        if self.exit_after_kill:
            self.returncode = self.kill_returncode

    def wait(self, timeout: float | None = None) -> int:
        self.events.append(("wait", timeout))
        if self._killed and self.exit_after_kill and self.returncode is not None:
            return self.returncode
        raise subprocess.TimeoutExpired(cmd=["fake-child"], timeout=timeout or 0.0)


class OwnedProcessBehaviorTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp_dir = tempfile.TemporaryDirectory(prefix="arc-smoke-ownership-test.")
        self.addCleanup(self.temp_dir.cleanup)
        self.root = Path(self.temp_dir.name)
        self.cargo_toml = self.root / "Cargo.toml"
        self.cargo_toml.write_text(
            '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "0.8.28"\n',
            encoding="utf-8",
        )
        self.genesis = self.root / "genesis.toml"
        self.genesis.write_text('chain_id = "arc-smoke-test"\n', encoding="utf-8")

    def spawn_sleeper(self, name: str, *, ignore_sigterm: bool = False) -> subprocess.Popen[bytes]:
        marker = self.root / f"{name}.ready"
        code = SIGTERM_IGNORING_SLEEPER_CODE if ignore_sigterm else SLEEPER_READY_CODE
        proc = subprocess.Popen(
            [sys.executable, "-B", "-I", "-c", code, str(marker)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        SMOKE.wait_for_ready_marker(proc, marker, 10.0, name)
        return proc

    def test_stop_owned_child_terminates_only_target_and_spares_sentinel(self) -> None:
        target = self.spawn_sleeper("target")
        sentinel: subprocess.Popen[bytes] | None = None
        try:
            sentinel = self.spawn_sleeper("sentinel")
            self.assertNotEqual(target.pid, sentinel.pid)

            stop_result = SMOKE.stop_owned_process(
                target,
                terminate_timeout_seconds=5.0,
                kill_timeout_seconds=5.0,
            )
            self.assertFalse(stop_result.already_exited)
            self.assertTrue(stop_result.terminated)
            self.assertIsNotNone(target.poll())

            time.sleep(0.15)
            self.assertIsNone(
                sentinel.poll(),
                "stopping the owned child unexpectedly terminated the unrelated sentinel",
            )
        finally:
            if target.poll() is None:
                SMOKE.stop_owned_process(target, 5.0, 5.0)
            if sentinel is not None:
                SMOKE.stop_owned_process(sentinel, 5.0, 5.0)

    def test_native_ownership_probe_api_and_cli_succeed(self) -> None:
        probe_result = SMOKE.run_native_ownership_probe(
            ready_timeout_seconds=10.0,
            terminate_timeout_seconds=5.0,
            kill_timeout_seconds=5.0,
        )
        self.assertTrue(probe_result.sentinel_survived_target_stop)
        self.assertFalse(probe_result.target_stop.already_exited)
        self.assertFalse(probe_result.sentinel_stop.already_exited)

        cli_run = subprocess.run(
            [sys.executable, "-B", "-I", str(HELPER_PATH), "probe"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=30.0,
            check=False,
        )
        self.assertEqual(cli_run.returncode, 0, cli_run.stderr)
        self.assertIn("sentinel_survived=True", cli_run.stdout)

    def test_stop_already_exited_child_succeeds_without_signaling(self) -> None:
        child = subprocess.Popen(
            [sys.executable, "-B", "-I", "-c", "raise SystemExit(0)"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        self.assertEqual(child.wait(timeout=10.0), 0)
        result = SMOKE.stop_owned_process(
            child,
            terminate_timeout_seconds=5.0,
            kill_timeout_seconds=5.0,
        )
        self.assertTrue(result.already_exited)
        self.assertFalse(result.terminated)
        self.assertFalse(result.killed)
        self.assertEqual(result.returncode, 0)

    def test_bounded_escalation_and_fail_closed_timeout_contract(self) -> None:
        escalated = FakeEscalatingProcess(exit_after_kill=True, kill_returncode=-9)
        result = SMOKE.stop_owned_process(
            escalated,
            terminate_timeout_seconds=0.25,
            kill_timeout_seconds=0.5,
        )
        self.assertEqual(
            escalated.events,
            [
                ("terminate", None),
                ("wait", 0.25),
                ("kill", None),
                ("wait", 0.5),
            ],
        )
        self.assertFalse(result.already_exited)
        self.assertTrue(result.terminated)
        self.assertTrue(result.killed)
        self.assertEqual(result.returncode, -9)

        stuck = FakeEscalatingProcess(exit_after_kill=False)
        with self.assertRaisesRegex(
            SMOKE.ProcessOwnershipError, "did not exit after terminate"
        ):
            SMOKE.stop_owned_process(
                stuck,
                terminate_timeout_seconds=0.1,
                kill_timeout_seconds=0.2,
            )
        self.assertEqual(
            stuck.events,
            [
                ("terminate", None),
                ("wait", 0.1),
                ("kill", None),
                ("wait", 0.2),
            ],
        )

    @unittest.skipIf(os.name == "nt", "requires POSIX SIGTERM ignore semantics")
    def test_bounded_escalation_reaps_real_sigterm_ignoring_child(self) -> None:
        stubborn = self.spawn_sleeper("stubborn", ignore_sigterm=True)
        try:
            result = SMOKE.stop_owned_process(
                stubborn,
                terminate_timeout_seconds=0.2,
                kill_timeout_seconds=5.0,
            )
            self.assertFalse(result.already_exited)
            self.assertTrue(result.terminated)
            self.assertTrue(result.killed)
            self.assertEqual(result.returncode, -signal.SIGKILL)
            self.assertEqual(stubborn.poll(), -signal.SIGKILL)
        finally:
            if stubborn.poll() is None:
                stubborn.kill()
                stubborn.wait(timeout=5.0)

    def test_msys_or_cygwin_runtime_on_windows_fails_closed(self) -> None:
        with mock.patch.dict(os.environ, {"RUNNER_OS": "Windows"}, clear=False):
            with mock.patch.object(SMOKE.os, "name", "posix"):
                with mock.patch.object(SMOKE.sys, "platform", "linux"):
                    with self.assertRaisesRegex(
                        SMOKE.ProcessOwnershipError, "native Win32 Python"
                    ):
                        SMOKE.ensure_native_process_ownership_runtime()
            with mock.patch.object(SMOKE.os, "name", "nt"):
                with mock.patch.object(SMOKE.sys, "platform", "win32"):
                    SMOKE.ensure_native_process_ownership_runtime()

        for platform_name in ("cygwin", "msys"):
            with self.subTest(platform=platform_name):
                with mock.patch.object(SMOKE.sys, "platform", platform_name):
                    with self.assertRaisesRegex(
                        SMOKE.ProcessOwnershipError, "native Win32 Python"
                    ):
                        SMOKE.ensure_native_process_ownership_runtime()

    def test_headless_smoke_succeeds_stops_node_cleans_temp_and_spares_sentinel(
        self,
    ) -> None:
        fake_cli = write_fake_cli(self.root / "fake_cli.py", "0.8.28")
        fake_node = write_fake_node(
            self.root / "fake_node_ok.py",
            version="0.8.28",
            mode="healthy",
            health_http_status=200,
            health_status_field="degraded",
        )
        isolated_parent = self.root / "smoke-parent-ok"
        isolated_parent.mkdir()
        rpc_port = allocate_loopback_port()
        p2p_port = allocate_loopback_port()

        sentinel = self.spawn_sleeper("smoke-sentinel")
        try:
            result = SMOKE.run_headless_smoke(
                node_command=[sys.executable, "-B", "-I", str(fake_node)],
                cli_command=[sys.executable, "-B", "-I", str(fake_cli)],
                cargo_toml=self.cargo_toml,
                genesis_path=self.genesis,
                rpc_host="127.0.0.1",
                rpc_port=rpc_port,
                p2p_port=p2p_port,
                health_timeout_seconds=10.0,
                poll_interval_seconds=0.05,
                terminate_timeout_seconds=5.0,
                kill_timeout_seconds=5.0,
                temp_dir_prefix="arc-test-ok.",
                temp_parent=isolated_parent,
            )
            self.assertEqual(result.expected_version, "0.8.28")
            self.assertEqual(result.health_status, "degraded")
            self.assertFalse(result.stop_result.already_exited)
            self.assertFalse(result.smoke_dir.exists())
            self.assertEqual(list(isolated_parent.iterdir()), [])

            post_probe = SMOKE.probe_localhost_health("127.0.0.1", rpc_port, 0.5)
            self.assertFalse(post_probe.ready)
            self.assertIsNone(
                sentinel.poll(),
                "headless smoke teardown unexpectedly stopped the unrelated sentinel",
            )
        finally:
            SMOKE.stop_owned_process(sentinel, 5.0, 5.0)

    def test_headless_smoke_early_exit_fails_with_log_and_cleans_temp_dir(self) -> None:
        fake_cli = write_fake_cli(self.root / "fake_cli_early.py", "0.8.28")
        fake_node = write_fake_node(
            self.root / "fake_node_early.py",
            version="0.8.28",
            mode="early_exit",
        )
        isolated_parent = self.root / "smoke-parent-early"
        isolated_parent.mkdir()

        with self.assertRaises(SMOKE.HeadlessSmokeError) as caught:
            SMOKE.run_headless_smoke(
                node_command=[sys.executable, "-B", "-I", str(fake_node)],
                cli_command=[sys.executable, "-B", "-I", str(fake_cli)],
                cargo_toml=self.cargo_toml,
                genesis_path=self.genesis,
                rpc_host="127.0.0.1",
                rpc_port=allocate_loopback_port(),
                p2p_port=allocate_loopback_port(),
                health_timeout_seconds=5.0,
                poll_interval_seconds=0.05,
                temp_dir_prefix="arc-test-early.",
                temp_parent=isolated_parent,
            )
        message = str(caught.exception)
        self.assertIn("exited prematurely with code 42", message)
        self.assertIn("simulated fatal node startup diagnostic", message)
        self.assertEqual(list(isolated_parent.iterdir()), [])

    def test_headless_smoke_unhealthy_timeout_stops_node_and_cleans_temp_dir(
        self,
    ) -> None:
        fake_cli = write_fake_cli(self.root / "fake_cli_timeout.py", "0.8.28")
        cases = (
            ("loading", 200, "loading", "non-ready status='loading'"),
            ("http503", 503, "error", "HTTP 503"),
        )
        for name, http_status, status_field, expected_detail in cases:
            with self.subTest(case=name):
                fake_node = write_fake_node(
                    self.root / f"fake_node_{name}.py",
                    version="0.8.28",
                    mode="healthy",
                    health_http_status=http_status,
                    health_status_field=status_field,
                )
                isolated_parent = self.root / f"smoke-parent-{name}"
                isolated_parent.mkdir()
                rpc_port = allocate_loopback_port()

                with self.assertRaises(SMOKE.HeadlessSmokeError) as caught:
                    SMOKE.run_headless_smoke(
                        node_command=[sys.executable, "-B", "-I", str(fake_node)],
                        cli_command=[sys.executable, "-B", "-I", str(fake_cli)],
                        cargo_toml=self.cargo_toml,
                        genesis_path=self.genesis,
                        rpc_host="127.0.0.1",
                        rpc_port=rpc_port,
                        p2p_port=allocate_loopback_port(),
                        health_timeout_seconds=2.5,
                        poll_interval_seconds=0.05,
                        request_timeout_seconds=1.0,
                        terminate_timeout_seconds=5.0,
                        kill_timeout_seconds=5.0,
                        temp_dir_prefix=f"arc-test-{name}.",
                        temp_parent=isolated_parent,
                    )
                self.assertIn("did not report truthful health", str(caught.exception))
                self.assertIn(expected_detail, str(caught.exception))
                self.assertEqual(list(isolated_parent.iterdir()), [])

                post_probe = SMOKE.probe_localhost_health("127.0.0.1", rpc_port, 0.5)
                self.assertFalse(post_probe.ready)
                self.assertIsNone(post_probe.http_status)

    @unittest.skipIf(os.name == "nt", "requires POSIX SIGTERM ignore semantics")
    def test_headless_smoke_escalates_to_kill_and_cleans_temp_dir(self) -> None:
        fake_cli = write_fake_cli(self.root / "fake_cli_esc.py", "0.8.28")
        fake_node = write_fake_node(
            self.root / "fake_node_esc.py",
            version="0.8.28",
            mode="healthy",
            health_http_status=200,
            health_status_field="ok",
            ignore_sigterm=True,
        )
        isolated_parent = self.root / "smoke-parent-esc"
        isolated_parent.mkdir()
        rpc_port = allocate_loopback_port()

        result = SMOKE.run_headless_smoke(
            node_command=[sys.executable, "-B", "-I", str(fake_node)],
            cli_command=[sys.executable, "-B", "-I", str(fake_cli)],
            cargo_toml=self.cargo_toml,
            genesis_path=self.genesis,
            rpc_host="127.0.0.1",
            rpc_port=rpc_port,
            p2p_port=allocate_loopback_port(),
            health_timeout_seconds=10.0,
            poll_interval_seconds=0.05,
            terminate_timeout_seconds=0.2,
            kill_timeout_seconds=5.0,
            temp_dir_prefix="arc-test-esc.",
            temp_parent=isolated_parent,
        )
        self.assertEqual(result.health_status, "ok")
        self.assertTrue(result.stop_result.terminated)
        self.assertTrue(result.stop_result.killed)
        self.assertEqual(result.stop_result.returncode, -signal.SIGKILL)
        self.assertFalse(result.smoke_dir.exists())
        self.assertEqual(list(isolated_parent.iterdir()), [])

    def test_headless_smoke_version_mismatch_fails_before_temp_creation(self) -> None:
        fake_cli = write_fake_cli(self.root / "fake_cli_ver.py", "0.8.28")
        fake_node = write_fake_node(
            self.root / "fake_node_ver.py",
            version="0.8.99",
            mode="healthy",
        )
        isolated_parent = self.root / "smoke-parent-ver"
        isolated_parent.mkdir()
        with self.assertRaisesRegex(SMOKE.HeadlessSmokeError, "does not match workspace version"):
            SMOKE.run_headless_smoke(
                node_command=[sys.executable, "-B", "-I", str(fake_node)],
                cli_command=[sys.executable, "-B", "-I", str(fake_cli)],
                cargo_toml=self.cargo_toml,
                genesis_path=self.genesis,
                rpc_host="127.0.0.1",
                rpc_port=allocate_loopback_port(),
                p2p_port=allocate_loopback_port(),
                temp_parent=isolated_parent,
            )
        self.assertEqual(list(isolated_parent.iterdir()), [])

    def test_cleanup_error_does_not_mask_primary_smoke_failure(self) -> None:
        fake_cli = write_fake_cli(self.root / "fake_cli_mask.py", "0.8.28")
        fake_node = write_fake_node(
            self.root / "fake_node_mask.py",
            version="0.8.28",
            mode="early_exit",
        )
        isolated_parent = self.root / "smoke-parent-mask"
        isolated_parent.mkdir()
        created_dirs: list[Path] = []
        real_remove = SMOKE.remove_isolated_directory

        def fail_remove(path: Path, *_args: Any, **_kwargs: Any) -> None:
            created_dirs.append(path)
            raise PermissionError("simulated locked directory")

        try:
            with mock.patch.object(SMOKE, "remove_isolated_directory", side_effect=fail_remove):
                with self.assertRaises(SMOKE.HeadlessSmokeError) as caught:
                    SMOKE.run_headless_smoke(
                        node_command=[sys.executable, "-B", "-I", str(fake_node)],
                        cli_command=[sys.executable, "-B", "-I", str(fake_cli)],
                        cargo_toml=self.cargo_toml,
                        genesis_path=self.genesis,
                        rpc_host="127.0.0.1",
                        rpc_port=allocate_loopback_port(),
                        p2p_port=allocate_loopback_port(),
                        health_timeout_seconds=5.0,
                        poll_interval_seconds=0.05,
                        temp_parent=isolated_parent,
                    )
            message = str(caught.exception)
            self.assertIn("exited prematurely with code 42", message)
            self.assertIn("simulated locked directory", message)
        finally:
            for directory in created_dirs:
                real_remove(directory)


class WorkflowTaskkillGuardTests(unittest.TestCase):
    def test_no_workflow_in_repository_invokes_taskkill(self) -> None:
        violations = find_workflow_taskkill_violations(WORKFLOWS_DIR)
        self.assertEqual(
            violations,
            [],
            "workflow files must not invoke taskkill:\n" + "\n".join(violations),
        )

    def test_guard_rejects_taskkill_across_line_breaks_whitespace_paths_and_quotes(
        self,
    ) -> None:
        unsafe_workflows = {
            "single_line_bare": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - run: taskkill /PID 123 /F\n"
            ),
            "single_line_exe": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: Bad cleanup\n"
                "        run: taskkill.exe /PID \"$node_pid\" /T /F\n"
            ),
            "multiline_backslash_continuation": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: Continued taskkill\n"
                "        shell: bash\n"
                "        run: |\n"
                "          MSYS_NO_PATHCONV=1 taskkill.exe \\\n"
                "            /PID \"$node_pid\" /T /F\n"
            ),
            "split_word_backslash_continuation": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: Split word\n"
                "        shell: bash\n"
                "        run: |\n"
                "          task\\\n"
                "          kill.exe /PID \"$node_pid\" /T /F\n"
            ),
            "powershell_backtick_continuation": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: PowerShell split\n"
                "        shell: pwsh\n"
                "        run: |\n"
                "          task`\n"
                "          kill.exe `\n"
                "            /PID $pid /F\n"
            ),
            "tabs_spaces_uppercase": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: Uppercase whitespace\n"
                "        run: |\n"
                "          \t  TASKKILL.EXE   /F   /PID 42\n"
            ),
            "yaml_folded_scalar": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: Folded scalar\n"
                "        run: >-\n"
                "          MSYS_NO_PATHCONV=1\n"
                "          taskkill.exe\n"
                "          /PID \"$probe_pid\" /T /F\n"
            ),
            "windows_system32_path": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - run: C:\\Windows\\System32\\taskkill.exe /PID 99 /F\n"
            ),
            "msys_system32_path": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - run: /c/Windows/System32/taskkill /PID 99 /F\n"
            ),
            "quote_and_escape_obfuscation": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - run: |\n"
                "          'task'\"kill\".exe /PID 99 /F\n"
            ),
            "backslash_escape_in_word": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - run: t\\askkill /PID 99 /F\n"
            ),
            "env_smuggling": (
                "jobs:\n"
                "  win:\n"
                "    steps:\n"
                "      - name: Env smuggling\n"
                "        env:\n"
                "          KILL_CMD: taskkill.exe\n"
                "        run: \"$KILL_CMD\" /PID 99 /F\n"
            ),
        }
        for name, content in unsafe_workflows.items():
            with self.subTest(case=name):
                violations = find_taskkill_violations_in_workflow_text(
                    content, f"{name}.yml"
                )
                self.assertTrue(
                    violations,
                    f"expected taskkill guard to reject synthetic workflow {name!r}",
                )

    def test_guard_accepts_safe_workflows_and_benign_identifiers(self) -> None:
        safe_workflows = {
            "native_python_smoke": (
                "jobs:\n"
                "  headless:\n"
                "    steps:\n"
                "      - name: Boot the headless node and require a truthful health response\n"
                "        shell: bash\n"
                "        run: |\n"
                "          set -Eeuo pipefail\n"
                "          \"$python_bin\" -B -I scripts/release/headless-node-smoke.py smoke \\\n"
                "            --node-binary \"$node\" \\\n"
                "            --cli-binary \"$cli\"\n"
            ),
            "benign_words_and_flags": (
                "jobs:\n"
                "  test:\n"
                "    steps:\n"
                "      - name: Run task_runner with kill_timeout\n"
                "        run: |\n"
                "          echo task-killer-notes my_taskkill_doc taskkiller\n"
                "          python3 -B -I scripts/release/headless-node-smoke.py probe \\\n"
                "            --kill-timeout-seconds 5\n"
            ),
        }
        for name, content in safe_workflows.items():
            with self.subTest(case=name):
                violations = find_taskkill_violations_in_workflow_text(
                    content, f"{name}.yml"
                )
                self.assertEqual(violations, [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
