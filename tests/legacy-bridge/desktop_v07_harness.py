#!/usr/bin/env python3
"""Faithful harness of the released v0.7.11 ARC desktop app's node lifecycle.

The v0.7.11 desktop app is a Tauri GUI. Its node handling is three small Rust
functions, reproduced here line for line (citations are to tag v0.7.11):

* `read_arc_node_version` (desktop/src-tauri/src/commands.rs:1097-1118):
  run `arc-node --version` and take the second whitespace token.
* `ensure_binary` (commands.rs:974-1075), called first by every
  `start_node`/`restart_node` (commands.rs:110, 140): if the managed binary's
  version differs from the app version "0.7.11", download
  `https://github.com/FerrumVir/arc-chain/releases/latest/download/<asset>`
  with no checksum or signature, write it to `arc-node.download`, rename it
  over `~/.arc/bin/arc-node`, and chmod 0755. Any HTTP error fails the start.
* `NodeManager::start` (node_manager.rs:96-240): pick the first free
  RPC/P2P pair in +10 steps (node_manager.rs:498-512), then spawn
  `--rpc 127.0.0.1:<p> --p2p-port <q> --data-dir ~/.arc --validator-seed
  <phrase> --eth-rpc-port 0 --seeds-file <bundled> --genesis <bundled>
  [--community-mode] [--model <m>]`, never `--stake`, with piped output and,
  on Windows, CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP. `stop` kills the
  direct child (node_manager.rs:317-327).

The only deliberate difference: "github.com" is a local HTTP server that plays
GitHub's `releases/latest/download` redirect, so the test can choose which
release is "Latest". `check-source` verifies those constructs still read the
same in the v0.7.11 tag before the scenario runs.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import shutil
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

WINDOWS = os.name == "nt"
CREATE_NO_WINDOW = 0x08000000
CREATE_NEW_PROCESS_GROUP = 0x00000200
REPO = "FerrumVir/arc-chain"
SEED_PHRASE = "harness amber cabin echo hazard orbit planet quantum rally sunset velvet window"

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import snapshot_tree  # noqa: E402


def creation_flags() -> int:
    return CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP if WINDOWS else 0


def platform_release_asset() -> str:
    machine = platform.machine().lower()
    if sys.platform == "darwin":
        return "arc-node-macos-arm64" if machine in ("arm64", "aarch64") else "arc-node-macos-x86_64"
    if WINDOWS and machine in ("amd64", "x86_64"):
        return "arc-node-windows-x86_64.exe"
    if sys.platform.startswith("linux") and machine in ("x86_64", "amd64"):
        return "arc-node-linux-x86_64"
    raise SystemExit(f"no v0.7.11 desktop asset for {sys.platform}/{machine}")


def managed_binary_path(home: Path) -> Path:
    return home / ".arc" / "bin" / ("arc-node.exe" if WINDOWS else "arc-node")


def resolve_data_dir(value: str, home: Path) -> Path:
    if value.startswith("~/"):
        return home / value[2:]
    return Path(value)


def read_arc_node_version(binary: Path) -> str | None:
    try:
        output = subprocess.run(
            [str(binary), "--version"],
            capture_output=True,
            timeout=60,
            creationflags=creation_flags() if WINDOWS else 0,
        )
    except OSError:
        return None
    if output.returncode != 0:
        return None
    tokens = output.stdout.decode("utf-8", "replace").split()
    return tokens[1] if len(tokens) > 1 else None


def ensure_binary(home: Path, github: str, desktop_version: str) -> dict[str, object]:
    target = managed_binary_path(home)
    if target.exists():
        version = read_arc_node_version(target)
        if version == desktop_version:
            return {"already_installed": True, "version": version}
    asset = platform_release_asset()
    url = f"{github}/{REPO}/releases/latest/download/{asset}"
    target.parent.mkdir(parents=True, exist_ok=True)
    try:
        with urllib.request.urlopen(url, timeout=600) as response:
            body = response.read()
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"release asset {asset} returned HTTP {error.code}") from None
    temporary = target.with_suffix(".download")
    temporary.write_bytes(body)
    for attempt in range(20):
        try:
            os.replace(temporary, target)
            break
        except PermissionError:
            if attempt == 19:
                raise
            time.sleep(0.5)
    if not WINDOWS:
        os.chmod(target, 0o755)
    return {"already_installed": False, "downloaded_bytes": len(body), "url": url}


def port_available(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        if not WINDOWS:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            probe.bind(("127.0.0.1", port))
            probe.listen(128)
        except OSError:
            return False
    return True


def choose_port_pair(rpc: int, p2p: int) -> tuple[int, int]:
    for index in range(5):
        if port_available(rpc + index * 10) and port_available(p2p + index * 10):
            return rpc + index * 10, p2p + index * 10
    raise RuntimeError("ports and 5 fallbacks all busy")


class DesktopNode:
    def __init__(self, home: Path, resources: dict[str, Path], log_path: Path) -> None:
        self.home = home
        self.resources = resources
        self.log_path = log_path
        self.process: subprocess.Popen[bytes] | None = None
        self.rpc_port = 0

    def start(self, config: dict[str, object]) -> list[str]:
        binary = managed_binary_path(self.home)
        data_dir = resolve_data_dir(str(config["data_dir"]), self.home)
        data_dir.mkdir(parents=True, exist_ok=True)
        rpc_port, p2p_port = choose_port_pair(int(config["rpc_port"]), int(config["p2p_port"]))
        args = [
            str(binary),
            "--rpc",
            f"127.0.0.1:{rpc_port}",
            "--p2p-port",
            str(p2p_port),
            "--data-dir",
            str(data_dir),
            "--validator-seed",
            SEED_PHRASE,
            "--eth-rpc-port",
            "0",
            "--seeds-file",
            str(self.resources["seeds"]),
            "--genesis",
            str(self.resources["genesis"]),
        ]
        if config["role"] == "worker" and config.get("model_path"):
            args.append("--community-mode")
        if config.get("model_path"):
            args += ["--model", str(config["model_path"])]
        environment = dict(os.environ, HOME=str(self.home))
        with self.log_path.open("ab") as log:
            self.process = subprocess.Popen(
                args,
                stdout=log,
                stderr=subprocess.STDOUT,
                env=environment,
                creationflags=creation_flags(),
            )
        self.rpc_port = rpc_port
        return args

    def stop(self) -> None:
        if self.process is not None:
            self.process.kill()
            self.process.wait(timeout=60)
            self.process = None


def start_node(node: DesktopNode, github: str, desktop_version: str, config: dict[str, object]) -> list[str]:
    ensure_binary(node.home, github, desktop_version)
    return node.start(config)


class FakeGitHub(ThreadingHTTPServer):
    def __init__(self) -> None:
        super().__init__(("127.0.0.1", 0), Handler)
        self.releases: dict[str, dict[str, bytes]] = {}
        self.latest = ""
        self.requests: list[str] = []

    @property
    def base(self) -> str:
        return f"http://127.0.0.1:{self.server_address[1]}"


class Handler(BaseHTTPRequestHandler):
    def do_GET(self) -> None:  # noqa: N802 - http.server API
        server: FakeGitHub = self.server  # type: ignore[assignment]
        server.requests.append(self.path)
        parts = self.path.strip("/").split("/")
        body = None
        if parts[:4] == ["FerrumVir", "arc-chain", "releases", "latest"] and len(parts) == 6:
            body = server.releases.get(server.latest, {}).get(parts[5])
        elif parts[:4] == ["FerrumVir", "arc-chain", "releases", "download"] and len(parts) == 6:
            body = server.releases.get(parts[4], {}).get(parts[5])
        if body is None:
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args: object) -> None:
        return


def sha256(path: Path) -> str:
    return snapshot_tree.sha256_file(path)


def http_json(port: int, path: str) -> dict[str, object]:
    with urllib.request.urlopen(f"http://127.0.0.1:{port}{path}", timeout=5) as response:
        return json.loads(response.read().decode("utf-8"))


def wait_health(
    port: int,
    seconds: int,
    process: subprocess.Popen[bytes] | None = None,
) -> dict[str, object]:
    deadline = time.time() + seconds
    while time.time() < deadline:
        if process is not None and process.poll() is not None:
            raise AssertionError(
                f"node launcher exited with code {process.returncode} before answering /health on 127.0.0.1:{port}"
            )
        try:
            return http_json(port, "/health")
        except (OSError, ValueError):
            time.sleep(1)
    raise AssertionError(f"nothing answered /health on 127.0.0.1:{port} within {seconds}s")


def collect_descendant_pids(root_pid: int, pairs: list[tuple[int, int]]) -> set[int]:
    children_by_parent: dict[int, list[int]] = {}
    for child_pid, parent_pid in pairs:
        children_by_parent.setdefault(parent_pid, []).append(child_pid)
    matched = {root_pid}
    queue = [root_pid]
    while queue:
        current = queue.pop(0)
        for child_pid in children_by_parent.get(current, ()):
            if child_pid not in matched:
                matched.add(child_pid)
                queue.append(child_pid)
    return matched


def process_tree(pid: int) -> list[dict[str, object]]:
    if WINDOWS:
        script = (
            "Get-CimInstance Win32_Process "
            "| Select-Object ProcessId,ParentProcessId,ExecutablePath,CommandLine | ConvertTo-Json -Compress"
        )
        raw = subprocess.run(
            ["powershell", "-NoProfile", "-Command", script], capture_output=True, text=True, check=True
        ).stdout.strip()
        rows = json.loads(raw) if raw else []
        rows = rows if isinstance(rows, list) else [rows]
        pairs = [
            (int(row["ProcessId"]), int(row["ParentProcessId"]))
            for row in rows
            if row.get("ProcessId") is not None and row.get("ParentProcessId") is not None
        ]
        matched = collect_descendant_pids(pid, pairs)
        return [
            {"pid": row["ProcessId"], "exe": row["ExecutablePath"], "cmdline": row["CommandLine"] or ""}
            for row in rows
            if row.get("ProcessId") is not None and int(row["ProcessId"]) in matched
        ]
    if sys.platform == "darwin":
        lines = subprocess.run(
            ["ps", "-eo", "pid=,ppid="], capture_output=True, text=True, check=True
        ).stdout.splitlines()
        pairs: list[tuple[int, int]] = []
        for line in lines:
            parts = line.split()
            if len(parts) == 2 and parts[0].isdigit() and parts[1].isdigit():
                pairs.append((int(parts[0]), int(parts[1])))
        matched = collect_descendant_pids(pid, pairs)
        rows: list[dict[str, object]] = []
        for row_pid in sorted(matched):
            comm = subprocess.run(
                ["ps", "-o", "comm=", "-p", str(row_pid)], capture_output=True, text=True
            ).stdout.strip()
            command = subprocess.run(
                ["ps", "-o", "command=", "-p", str(row_pid)], capture_output=True, text=True
            ).stdout.strip()
            if comm or command:
                rows.append({"pid": row_pid, "exe": comm, "cmdline": command})
        return rows
    pairs = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        row_pid = int(entry.name)
        try:
            status_text = (entry / "status").read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for line in status_text.splitlines():
            if line.startswith("PPid:"):
                parts = line.split()
                if len(parts) == 2 and parts[1].isdigit():
                    pairs.append((row_pid, int(parts[1])))
                break
    matched = collect_descendant_pids(pid, pairs)
    rows = []
    for row_pid in sorted(matched):
        try:
            exe = os.readlink(f"/proc/{row_pid}/exe")
            cmdline = Path(f"/proc/{row_pid}/cmdline").read_bytes().replace(b"\0", b" ").decode("utf-8", "replace")
        except OSError:
            continue
        rows.append({"pid": row_pid, "exe": exe, "cmdline": cmdline})
    return rows


def node_process(pid: int, node_binary: Path) -> dict[str, object]:
    for row in process_tree(pid):
        if Path(str(row["exe"])).resolve() == node_binary.resolve():
            return row
    raise AssertionError(f"the pinned node {node_binary} is not running under pid {pid}: {process_tree(pid)}")


def pid_alive(pid: int) -> bool:
    if WINDOWS:
        out = subprocess.run(
            ["powershell", "-NoProfile", "-Command", f"Get-Process -Id {pid} -ErrorAction SilentlyContinue"],
            capture_output=True,
            text=True,
        ).stdout
        return bool(out.strip())
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def assert_no_seed(paths: list[Path], extra: str) -> list[str]:
    needle = SEED_PHRASE.encode("utf-8")
    assert SEED_PHRASE not in extra, "the seed phrase reached the bridged node's command line"
    unreadable: list[str] = []
    for root in paths:
        for path in [root] if root.is_file() else root.rglob("*"):
            if not path.is_file():
                continue
            if path.parent.name == "models" and (
                path.suffix == ".gguf" or path.name.endswith(".gguf.partial")
            ):
                continue
            try:
                payload = path.read_bytes()
            except (PermissionError, FileNotFoundError):
                unreadable.append(str(path))
                continue
            if needle in payload:
                raise AssertionError(f"the seed phrase leaked into {path}")
    return unreadable


def bridge_identity(state_path: Path) -> dict[str, str]:
    state = json.loads(state_path.read_text(encoding="utf-8"))
    return {
        "address": state["node_address"],
        "data": state["node_data_dir"],
        "key_sha256": sha256(Path(state["node_keyfile"])),
        "genesis_sha256": sha256(Path(state["node_data_dir"]) / "genesis.network-hash"),
    }


def read_wal_snapshot(data_dir: Path) -> bytes:
    wal_path = data_dir / "state.wal"
    assert wal_path.is_file(), f"bridged node wrote no state WAL at {wal_path}"
    size = wal_path.stat().st_size
    assert 0 < size <= 8 * 1024 * 1024, f"unexpected isolated WAL size {size} at {wal_path}"
    return wal_path.read_bytes()


def assert_wal_prefix_retained(data_dir: Path, expected_prefix: bytes, label: str) -> bytes:
    wal_path = data_dir / "state.wal"
    assert wal_path.is_file(), f"{label}: missing state WAL at {wal_path}"
    size = wal_path.stat().st_size
    assert 0 < size <= 8 * 1024 * 1024, f"{label}: unexpected isolated WAL size {size}"
    with wal_path.open("rb") as stream:
        head = stream.read(len(expected_prefix))
    assert expected_prefix and head == expected_prefix, f"{label}: persisted WAL prefix changed or was truncated"
    return wal_path.read_bytes()


def verify_running_bridge_node(
    node: DesktopNode,
    expected_binary: Path,
    expected_sha: str | None,
    expected_version: str,
    timeout: int,
    expected_address: str | None = None,
) -> tuple[dict[str, object], dict[str, object], dict[str, object]]:
    assert node.process is not None, "desktop node process was not started"
    health = wait_health(node.rpc_port, timeout, node.process)
    assert health["chain_participation_enabled"] is False, health
    info = http_json(node.rpc_port, "/node/info")
    assert info["stake"] == 0, info
    assert info["version"] == expected_version, info
    validator_address = str(info["validator"]).removeprefix("0x")
    if expected_address is not None:
        assert validator_address == expected_address, info
    assert expected_binary.is_file(), f"expected node binary missing: {expected_binary}"
    if expected_sha is not None:
        assert sha256(expected_binary) == expected_sha, expected_binary
    running = node_process(node.process.pid, expected_binary)
    cmdline = str(running["cmdline"])
    assert "--rpc" in cmdline and f"127.0.0.1:{node.rpc_port}" in cmdline, cmdline
    return health, info, running


def stop_and_verify_tree_exit(
    node: DesktopNode,
    tracked_pids: list[int],
    timeout_seconds: float = 30.0,
) -> None:
    unique_pids = list(dict.fromkeys(tracked_pids))
    node.stop()
    deadline = time.monotonic() + timeout_seconds
    while True:
        still_alive = [tracked for tracked in unique_pids if pid_alive(tracked)]
        if not still_alive:
            return
        if time.monotonic() >= deadline:
            break
        time.sleep(0.25)
    raise AssertionError(f"stopping the desktop's child left node pid(s) {still_alive} running")


def stop_and_verify_child_exit(
    node: DesktopNode,
    running_pid: int,
    timeout_seconds: float = 30.0,
) -> None:
    stop_and_verify_tree_exit(node, [running_pid], timeout_seconds=timeout_seconds)


def previous_bridge_payload(asset: str, evidence: Path) -> tuple[str, str, bytes]:
    previous = json.loads((HERE / "previous-release.json").read_text(encoding="utf-8"))
    assert previous["schema"] == "arc.legacy-bridge.previous-release.v1"
    tag = previous["bridge_tag"]
    node_tag = previous["node_tag"]
    assert isinstance(tag, str) and tag.startswith("v")
    assert isinstance(node_tag, str) and node_tag.startswith("v")
    expected = previous["assets"][asset]
    assert 0 < expected["size"] <= 4 * 1024 * 1024
    url = f"https://github.com/{REPO}/releases/download/{tag}/{asset}"
    with urllib.request.urlopen(url, timeout=60) as response:
        payload = response.read(expected["size"] + 1)
    assert len(payload) == expected["size"], "previous bridge size differs from the immutable release"
    assert hashlib.sha256(payload).hexdigest() == expected["sha256"], "previous bridge digest differs"
    (evidence / "previous-release.json").write_text(json.dumps(previous, indent=2) + "\n", encoding="utf-8")
    return tag, node_tag, payload


def run(args: argparse.Namespace) -> None:
    scenario: str = args.scenario
    evidence: Path = args.evidence.resolve()
    evidence.mkdir(parents=True, exist_ok=True)
    pins = json.loads(args.pins.read_text(encoding="utf-8"))
    asset = platform_release_asset()
    node_tag = pins["node_release"]["tag"]
    node_version = pins["node_release"]["version"]
    node_asset = {
        "arc-node-linux-x86_64": "arc-node-linux-x86_64",
        "arc-node-windows-x86_64.exe": "arc-node-windows-x86_64.exe",
        "arc-node-macos-arm64": "arc-node-macos-arm64",
        "arc-node-macos-x86_64": "arc-node-macos-x86_64",
    }[asset]
    pinned_node_sha = pins["node_release"]["assets"][node_asset]["sha256"]
    privacy_safe = pins["node_release"]["worker_names_privacy_safe"] is True
    report: dict[str, object] = {"scenario": scenario, "platform": asset, "node_release": node_tag}

    home = (evidence / "home").resolve()
    shutil.rmtree(home, ignore_errors=True)
    arc = home / ".arc"
    (arc / "bin").mkdir(parents=True)
    resources = {"seeds": args.legacy_seeds.resolve(), "genesis": args.legacy_genesis.resolve()}
    github = FakeGitHub()
    threading.Thread(target=github.serve_forever, daemon=True).start()
    github.releases["v0.7.7"] = {asset: args.legacy_node.read_bytes()}
    github.releases["v0.7.11"] = {"latest.json": b"{}"}
    bridge_tag = "v" + pins["bridge_version"]
    github.releases[bridge_tag] = {asset: args.bridge.read_bytes()}
    config = {"rpc_port": 9944, "p2p_port": 9945, "data_dir": "~/.arc", "role": "worker", "model_path": None}
    node = DesktopNode(home, resources, evidence / "desktop-node.log")
    bridge_root = arc / "legacy-bridge"
    node_binary = bridge_root / "releases" / node_tag / node_asset

    try:
        print("== v0.7.7 era: the app and its node agree; the node writes real v0.7 state")
        shutil.copyfile(args.legacy_node, managed_binary_path(home))
        if not WINDOWS:
            os.chmod(managed_binary_path(home), 0o755)
        github.latest = "v0.7.7"
        start_node(node, github.base, "0.7.7", config)
        assert node.process is not None
        v07_pid = node.process.pid
        wait_health(node.rpc_port, 90, node.process)
        time.sleep(10)
        stop_and_verify_child_exit(node, v07_pid)
        v07_files = sorted(p.name for p in arc.iterdir())
        report["v07_data_entries"] = v07_files
        assert (arc / "state.wal").is_file(), f"v0.7.7 wrote no state WAL: {v07_files}"

        print("== today: a v0.7.11 app cannot start its node because Latest has no arc-node asset")
        github.latest = "v0.7.11"
        try:
            start_node(node, github.base, "0.7.11", config)
            raise AssertionError("a v0.7.11 desktop started a node from a desktop-only Latest")
        except RuntimeError as error:
            report["stranded_error"] = str(error)
            assert "returned HTTP 404" in str(error)
        snapshot_tree.write_json(evidence / "v07-data.before.json", {"entries": snapshot_tree.snapshot(arc, True)})

        previous_tag = ""
        previous_node_tag = ""
        previous_node_version = ""
        previous_node_binary = Path()
        previous_node_sha = ""
        previous_state_path: Path | None = None
        original_identity: dict[str, str] | None = None
        original_wal = b""
        preserved_data = Path()

        if scenario == "previous-bridge":
            print("== an existing bridge install creates the identity and data retained across upgrades")
            previous_tag, previous_node_tag, previous_payload = previous_bridge_payload(asset, evidence)
            previous_node_version = previous_node_tag.removeprefix("v")
            previous_node_binary = bridge_root / "releases" / previous_node_tag / node_asset
            github.releases[previous_tag] = {asset: previous_payload}
            github.latest = previous_tag
            start_node(node, github.base, "0.7.11", config)
            _, previous_info, previous_running = verify_running_bridge_node(
                node,
                previous_node_binary,
                None,
                previous_node_version,
                240,
            )
            previous_node_sha = sha256(previous_node_binary)
            previous_states = list(bridge_root.glob("nodes/desktop-*/bridge-state.json"))
            assert len(previous_states) == 1
            previous_state_path = previous_states[0]
            previous_state = json.loads(previous_state_path.read_text(encoding="utf-8"))
            assert previous_state["node_address"] == str(previous_info["validator"]).removeprefix("0x")
            stop_and_verify_child_exit(node, int(previous_running["pid"]))
            original_identity = bridge_identity(previous_state_path)
            original_wal = read_wal_snapshot(Path(original_identity["data"]))
            preserved_data = Path(original_identity["data"]) / "bridge-upgrade-preservation.txt"
            preserved_data.write_bytes(b"preserve existing bridge data\n")
            report["previous_bridge_identity"] = original_identity

        print("== the bridge is Latest: the next start installs it and the node joins as v0.8 stake 0")
        log_path = evidence / "desktop-node.log"
        log_offset = log_path.stat().st_size if log_path.is_file() else 0
        github.latest = bridge_tag
        started = time.time()
        argv = start_node(node, github.base, "0.7.11", config)
        report["spawn_argv"] = [arg if arg != SEED_PHRASE else "<seed phrase>" for arg in argv]
        assert "--stake" not in argv, "the v0.7 desktop never passed --stake"
        health, info, running = verify_running_bridge_node(
            node,
            node_binary,
            pinned_node_sha,
            node_version,
            240,
            expected_address=original_identity["address"] if original_identity is not None else None,
        )
        report["first_start_seconds"] = round(time.time() - started, 1)
        report["health"], report["node_info"] = health, info
        report["node_process"] = {k: v for k, v in running.items() if k != "cmdline"}
        cmdline = str(running["cmdline"])
        for required in ("--stake 0", "--min-stake 0"):
            assert required in cmdline, f"{required} missing from {cmdline}"
        for forbidden in ("--validator-seed", "--shard-range", "--insecure-dev-validator-seed"):
            assert forbidden not in cmdline, f"{forbidden} in {cmdline}"
        promoted_shard = "--community-shard-worker" in cmdline
        if promoted_shard:
            assert privacy_safe, "non-privacy-safe pin must never activate compute"
            for required in ("--threads 1", "--model"):
                assert required in cmdline, f"{required} missing from {cmdline}"
            for forbidden in ("--full-integer-worker", "--community-mode", "--community-rpc-url", "--no-community"):
                assert forbidden not in cmdline, f"{forbidden} in {cmdline}"
        else:
            expected_mode = "--community-mode" if privacy_safe else "--no-community"
            assert expected_mode in cmdline, f"{expected_mode} missing from {cmdline}"
            assert "--model" not in cmdline, f"--model in observer cmdline: {cmdline}"
            if privacy_safe:
                assert "--no-community" not in cmdline, f"--no-community in {cmdline}"
                assert cmdline.count("--community-rpc-url") == len(pins["community_rpc_origins"]), cmdline
        states = list(bridge_root.glob("nodes/desktop-*/bridge-state.json"))
        assert len(states) == 1, states
        state = json.loads(states[0].read_text(encoding="utf-8"))
        report["bridge_state"] = state
        assert state["legacy_kind"] == "desktop" and state["stake"] == 0
        assert state["community_registration"] is privacy_safe, state
        if promoted_shard:
            assert state["compute"].startswith("on (partial shard, "), state
        else:
            assert state["compute"].startswith("off:"), state
        assert state["node_address"] == str(info["validator"]).removeprefix("0x")
        if previous_state_path is not None:
            assert states[0] == previous_state_path, "upgrade replaced the bridge context"
        else:
            assert state["archive_generation"] == 1, state
        assert (states[0].parent / "data" / "genesis.network-hash").is_file()
        assert not (arc / "genesis.network-hash").exists(), "v0.8 initialized the v0.7 data directory"
        candidate_log = log_path.read_bytes()[log_offset:].decode("utf-8", errors="replace")
        assert "Your ARC node is upgrading to the new network" in candidate_log
        assert "Settings > Check for updates > Install" in candidate_log
        snapshot_tree.write_json(evidence / "v07-data.after.json", {"entries": snapshot_tree.snapshot(arc, True)})
        before = json.loads((evidence / "v07-data.before.json").read_text(encoding="utf-8"))["entries"]
        after = json.loads((evidence / "v07-data.after.json").read_text(encoding="utf-8"))["entries"]
        assert before == after and "state.wal" in before, "the v0.7 data changed"
        locked = assert_no_seed([bridge_root], cmdline)
        report["seed_scan_locked_by_running_node"] = locked
        bridge_outputs = [
            path
            for path in locked
            if Path(path).name in ("bridge.log", "bridge-state.json")
            or Path(path).name.startswith("v0.7-data-archive")
        ]
        assert not bridge_outputs, f"bridge outputs could not be scanned: {bridge_outputs}"

        print("== stop and start again: the launcher is fetched again, the verified cache is reused")
        assert node.process is not None
        first_tree_pids = [int(row["pid"]) for row in process_tree(node.process.pid)] + [int(running["pid"])]
        stop_and_verify_tree_exit(node, first_tree_pids)
        if original_identity is None:
            original_identity = bridge_identity(states[0])
            original_wal = read_wal_snapshot(Path(original_identity["data"]))
            preserved_data = Path(original_identity["data"]) / "bridge-upgrade-preservation.txt"
            preserved_data.write_bytes(b"preserve existing bridge data\n")
            report["fresh_bridge_identity"] = original_identity
        else:
            assert bridge_identity(states[0]) == original_identity, "upgrade changed the existing bridge identity or genesis"
            assert preserved_data.read_bytes() == b"preserve existing bridge data\n"
            assert_wal_prefix_retained(Path(original_identity["data"]), original_wal, "candidate upgrade")

        start_node(node, github.base, "0.7.11", config)
        _, restart_info, restart_running = verify_running_bridge_node(
            node,
            node_binary,
            pinned_node_sha,
            node_version,
            120,
            expected_address=original_identity["address"],
        )
        report["restart_node_info"] = restart_info
        state = json.loads(states[0].read_text(encoding="utf-8"))
        assert state["node_address"] == original_identity["address"], "a restart changed the identity"
        bridge_log = (bridge_root / "bridge.log").read_text(encoding="utf-8")
        assert f"reusing the verified {node_tag} release cache" in bridge_log
        after_restart = snapshot_tree.snapshot(arc, True)
        assert after_restart == before, "the v0.7 data changed across a restart"
        assert node.process is not None
        restart_tree_pids = [int(row["pid"]) for row in process_tree(node.process.pid)] + [int(restart_running["pid"])]
        stop_and_verify_tree_exit(node, restart_tree_pids)
        assert bridge_identity(states[0]) == original_identity, "restart changed the bridge identity or genesis"
        assert preserved_data.read_bytes() == b"preserve existing bridge data\n"
        assert_wal_prefix_retained(Path(original_identity["data"]), original_wal, "candidate restart")

        print("== explicit desktop compute opt-out stays observer without launching model preparation")
        opt_out = subprocess.run(
            [str(managed_binary_path(home)), "--legacy-bridge-compute", "off"],
            capture_output=True,
            text=True,
            env=dict(os.environ, HOME=str(home)),
            creationflags=creation_flags() if WINDOWS else 0,
            check=True,
        )
        assert "Compute contribution is off" in opt_out.stdout, opt_out.stdout
        consent_path = states[0].parent / "compute-consent"
        assert consent_path.read_text(encoding="utf-8").strip() == "no"
        start_node(node, github.base, "0.7.11", config)
        _, opt_out_info, opt_out_running = verify_running_bridge_node(
            node,
            node_binary,
            pinned_node_sha,
            node_version,
            120,
            expected_address=original_identity["address"],
        )
        assert node.process is not None
        opt_out_tree = process_tree(node.process.pid)
        assert not any("--legacy-bridge-prepare-model" in str(row["cmdline"]) for row in opt_out_tree), opt_out_tree
        opt_out_cmdline = str(opt_out_running["cmdline"])
        assert "--model" not in opt_out_cmdline, opt_out_cmdline
        assert "--community-shard-worker" not in opt_out_cmdline, opt_out_cmdline
        opt_out_state = json.loads(states[0].read_text(encoding="utf-8"))
        if privacy_safe:
            assert opt_out_state["compute"] == "off: the operator turned compute contribution off", opt_out_state
        else:
            assert opt_out_state["compute"].startswith("off:"), opt_out_state
        report["opt_out_node_info"] = opt_out_info
        stop_and_verify_tree_exit(
            node,
            [int(row["pid"]) for row in opt_out_tree] + [int(opt_out_running["pid"])],
        )
        assert consent_path.read_text(encoding="utf-8").strip() == "no"

        if scenario == "previous-bridge":
            print("== the previous node reopens upgraded data after the desktop kills its child")
            github.latest = previous_tag
            start_node(node, github.base, "0.7.11", config)
            _, rollback_info, rollback_running = verify_running_bridge_node(
                node,
                previous_node_binary,
                previous_node_sha,
                previous_node_version,
                120,
                expected_address=original_identity["address"],
            )
            stop_and_verify_child_exit(node, int(rollback_running["pid"]))
            assert bridge_identity(states[0]) == original_identity, "rollback changed the bridge identity or genesis"
            assert preserved_data.read_bytes() == b"preserve existing bridge data\n"
            assert_wal_prefix_retained(Path(original_identity["data"]), original_wal, "previous-bridge downgrade")
            report["previous_bridge_rollback"] = rollback_info

            github.latest = bridge_tag
            start_node(node, github.base, "0.7.11", config)
            _, recovered_info, recovered_running = verify_running_bridge_node(
                node,
                node_binary,
                pinned_node_sha,
                node_version,
                120,
                expected_address=original_identity["address"],
            )
            stop_and_verify_child_exit(node, int(recovered_running["pid"]))
            assert bridge_identity(states[0]) == original_identity, "recovery changed the bridge identity or genesis"
            assert preserved_data.read_bytes() == b"preserve existing bridge data\n"
            assert_wal_prefix_retained(Path(original_identity["data"]), original_wal, "candidate recovery")
            assert snapshot_tree.snapshot(arc, True) == before, "rollback and recovery changed v0.7 data"
            report["bridge_rollback_recovery"] = recovered_info

        report["fake_github_requests"] = github.requests
        (evidence / "desktop-report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        print(f"PASS: v0.7.11 desktop ({scenario}) on {asset} bridged to {node_tag} at stake 0; v0.7 data untouched")
    finally:
        node.stop()
        github.shutdown()
        github.server_close()


def check_source(repo: Path) -> None:
    def show(path: str) -> str:
        return subprocess.run(
            ["git", "-C", str(repo), "show", f"v0.7.11:{path}"], capture_output=True, text=True, check=True
        ).stdout

    commands = show("desktop/src-tauri/src/commands.rs")
    manager = show("desktop/src-tauri/src/node_manager.rs")
    conf = json.loads(show("desktop/src-tauri/tauri.conf.json"))
    expected = {
        commands: [
            "ensure_binary(app.clone()).await?;",
            "Some(ref v) if v == EXPECTED_NODE_VERSION",
            '"https://github.com/FerrumVir/arc-chain/releases/latest/download/{}"',
            'let tmp = target.with_extension("download");',
            "std::fs::rename(&tmp, &target)",
            "stdout.split_whitespace().nth(1)",
            '("linux", "x86_64") => Some("arc-node-linux-x86_64")',
            '("windows", "x86_64") => Some("arc-node-windows-x86_64.exe")',
        ],
        manager: [
            '.arg(format!("127.0.0.1:{}", rpc_port))',
            '.arg("--data-dir")',
            '.arg("--validator-seed")',
            '.arg("--eth-rpc-port")',
            'cmd.arg("--seeds-file").arg(seeds);',
            'cmd.arg("--genesis").arg(genesis);',
            'if config.role == "worker" && config.model_path.is_some() {',
            "let rpc = preferred_rpc + (i * 10);",
            "let _ = child.kill().await;",
        ],
    }
    for source, needles in expected.items():
        for needle in needles:
            assert needle in source, f"v0.7.11 no longer contains {needle!r}"
    assert "--stake" not in manager, "the v0.7.11 desktop passes --stake after all"
    assert conf["version"] == "0.7.11"
    assert conf["plugins"]["updater"]["endpoints"] == [
        "https://github.com/FerrumVir/arc-chain/releases/latest/download/latest.json"
    ]
    print("v0.7.11 desktop source matches every construct this harness reproduces")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)
    source = sub.add_parser("check-source")
    source.add_argument("--repo", type=Path, required=True)
    scenario = sub.add_parser("run")
    scenario.add_argument("--bridge", type=Path, required=True)
    scenario.add_argument("--legacy-node", type=Path, required=True)
    scenario.add_argument("--legacy-seeds", type=Path, required=True)
    scenario.add_argument("--legacy-genesis", type=Path, required=True)
    scenario.add_argument("--pins", type=Path, required=True)
    scenario.add_argument("--evidence", type=Path, required=True)
    scenario.add_argument(
        "--scenario",
        choices=("fresh", "previous-bridge"),
        default="fresh",
    )
    args = parser.parse_args()
    if args.command == "check-source":
        check_source(args.repo)
    else:
        run(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
