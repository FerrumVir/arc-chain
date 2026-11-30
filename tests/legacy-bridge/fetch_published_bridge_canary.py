#!/usr/bin/env python3
from __future__ import annotations

import argparse
import errno
import hashlib
import http.client
import importlib.util
import json
import os
from pathlib import Path
import re
import selectors
import signal
import stat
import subprocess
import sys
import time
import urllib.error
from urllib.parse import urlparse
import urllib.request

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from fetch_release_metadata import (
    MAX_METADATA_BYTES,
    RejectMetadataRedirects,
    fetch_latest_release_metadata,
)

REPOSITORY = "FerrumVir/arc-chain"
API_BASE = f"https://api.github.com/repos/{REPOSITORY}"
DOWNLOAD_BASE = f"https://github.com/{REPOSITORY}/releases/download"
CANONICAL_GIT_URL = f"https://github.com/{REPOSITORY}.git"
ALLOWED_PUBLISHERS = frozenset({"FerrumVir", "github-actions[bot]"})
LINUX_ASSET = "arc-node-linux-x86_64"
LATEST_JSON_ASSET = "latest.json"
CHECKSUMS_ASSET = "SHA256SUMS"
EXPECTED_LAUNCHER_ASSETS = (
    "arc-node-linux-aarch64",
    "arc-node-linux-x86_64",
    "arc-node-macos-arm64",
    "arc-node-macos-x86_64",
    "arc-node-windows-x86_64.exe",
)
EXPECTED_MANIFEST_ENTRIES = frozenset((*EXPECTED_LAUNCHER_ASSETS, LATEST_JSON_ASSET))
EXPECTED_RELEASE_ASSETS = frozenset((*EXPECTED_MANIFEST_ENTRIES, CHECKSUMS_ASSET))

BRIDGE_TAG_RE = re.compile(r"v0\.7\.(?:0|[1-9][0-9]*)\Z")
NODE_TAG_RE = re.compile(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\Z")
SHA256_RE = re.compile(r"[0-9a-f]{64}\Z")
SHA40_RE = re.compile(r"[0-9a-f]{40}\Z")
CHECKSUM_LINE_RE = re.compile(r"([0-9a-f]{64})  ([A-Za-z0-9_.-]+)\Z")

MAX_PINS_BYTES = 1024 * 1024
MAX_LAUNCHER_BYTES = 16 * 1024 * 1024
MAX_LATEST_JSON_BYTES = 4 * 1024 * 1024
MAX_BRIDGE_CHECKSUMS_BYTES = 64 * 1024
MAX_SIGNED_MANIFEST_BYTES = 1024 * 1024
MAX_ASSET_REDIRECTS = 5
DOWNLOAD_CHUNK_BYTES = 64 * 1024
MAX_PROBE_OUTPUT_BYTES = 4096
MAX_SUBPROCESS_OUTPUT_BYTES = 64 * 1024
REAP_TIMEOUT_SECONDS = 5.0
TOKEN_ENV_NAMES = ("GH_TOKEN", "GITHUB_TOKEN")
TRANSIENT_HTTP_ERRORS = (
    urllib.error.URLError,
    TimeoutError,
    ConnectionError,
    http.client.HTTPException,
)


def asset_size_limit(name: str) -> int:
    if name == CHECKSUMS_ASSET:
        return MAX_BRIDGE_CHECKSUMS_BYTES
    if name == LATEST_JSON_ASSET:
        return MAX_LATEST_JSON_BYTES
    if name in EXPECTED_LAUNCHER_ASSETS:
        return MAX_LAUNCHER_BYTES
    raise ValueError(f"unexpected release asset name: {name!r}")


def require_positive_int(value: object, label: str) -> int:
    if type(value) is not int or value <= 0:
        raise ValueError(f"{label} must be a positive integer")
    return value


def validate_tag_and_digest(tag: str, expected_sha256: str) -> tuple[str, str]:
    if not isinstance(tag, str) or not tag:
        raise ValueError("published_bridge_tag is required in published canary mode")
    if not isinstance(expected_sha256, str) or not expected_sha256:
        raise ValueError("expected_linux_sha256 is required in published canary mode")
    if BRIDGE_TAG_RE.fullmatch(tag) is None:
        raise ValueError(f"published_bridge_tag must be an exact v0.7.x bridge tag, got {tag!r}")
    if SHA256_RE.fullmatch(expected_sha256) is None:
        raise ValueError("expected_linux_sha256 must be 64 lowercase hex characters")
    return tag, expected_sha256


def sanitized_env(*, keep_tokens: bool) -> dict[str, str]:
    env = dict(os.environ)
    if not keep_tokens:
        for name in TOKEN_ENV_NAMES:
            env.pop(name, None)
    return env


def scrub_tokens_from_process() -> None:
    for name in TOKEN_ENV_NAMES:
        os.environ.pop(name, None)


def reject_unsafe_output_path(path: Path, label: str) -> None:
    if not str(path) or ".." in path.parts:
        raise ValueError(f"{label} must not be empty or contain parent traversal")
    if path.exists() or path.is_symlink():
        raise ValueError(f"{label} already exists or is a symlink: {path}")
    current = path.parent
    probe = Path(current.anchor) if current.is_absolute() else Path(".")
    parts = current.parts[1:] if current.is_absolute() else current.parts
    for part in parts:
        probe = probe / part
        if probe.is_symlink():
            raise ValueError(f"{label} traverses a symlinked directory: {probe}")
        if probe.exists() and not probe.is_dir():
            raise ValueError(f"{label} parent is not a directory: {probe}")


def ensure_real_directory(directory: Path, label: str) -> None:
    if ".." in directory.parts:
        raise ValueError(f"{label} must not contain parent traversal")
    probe = Path(directory.anchor) if directory.is_absolute() else Path(".")
    parts = directory.parts[1:] if directory.is_absolute() else directory.parts
    for part in parts:
        probe = probe / part
        if probe.is_symlink():
            raise ValueError(f"{label} traverses a symlinked directory: {probe}")
        if probe.exists():
            if not probe.is_dir():
                raise ValueError(f"{label} parent is not a directory: {probe}")
        else:
            probe.mkdir(mode=0o755)


def write_regular_file_exclusive(path: Path, payload: bytes, mode: int, label: str) -> None:
    reject_unsafe_output_path(path, label)
    ensure_real_directory(path.parent, label)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, mode)
    handle = None
    completed = False
    try:
        handle = os.fdopen(descriptor, "wb")
        handle.write(payload)
        handle.flush()
        if hasattr(os, "fchmod"):
            os.fchmod(handle.fileno(), mode)
        os.fsync(handle.fileno())
        handle.close()
        handle = None
        completed = True
    finally:
        if handle is not None:
            try:
                handle.close()
            except OSError:
                pass
        elif not completed:
            try:
                os.close(descriptor)
            except OSError:
                pass
        if not completed:
            try:
                path.unlink()
            except OSError:
                pass


def read_regular_json(path: Path, max_bytes: int, label: str) -> dict[str, object]:
    if ".." in path.parts:
        raise ValueError(f"{label} must not contain parent traversal")
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags)
    with os.fdopen(descriptor, "rb") as handle:
        info = os.fstat(handle.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size <= 0 or info.st_size > max_bytes:
            raise ValueError(f"{label} must be a bounded regular file")
        raw = handle.read(max_bytes + 1)
    if len(raw) > max_bytes:
        raise ValueError(f"{label} grew beyond its size bound")
    parsed = json.loads(raw.decode("utf-8"))
    if not isinstance(parsed, dict):
        raise ValueError(f"{label} must contain a JSON object")
    return parsed


def load_pins(pins_path: Path) -> dict[str, object]:
    pins = read_regular_json(pins_path, MAX_PINS_BYTES, "pins file")
    if pins.get("schema") != "arc.legacy-bridge.pins.v1":
        raise ValueError("unexpected legacy bridge pins schema")
    if pins.get("repository") != REPOSITORY:
        raise ValueError("legacy bridge pins target another repository")
    bridge_version = pins.get("bridge_version")
    if not isinstance(bridge_version, str) or BRIDGE_TAG_RE.fullmatch("v" + bridge_version) is None:
        raise ValueError("legacy bridge pins carry an invalid bridge_version")
    node_release = pins.get("node_release")
    if not isinstance(node_release, dict):
        raise ValueError("legacy bridge pins are missing node_release")
    node_tag = node_release.get("tag")
    node_version = node_release.get("version")
    node_commit = node_release.get("commit")
    if not isinstance(node_tag, str) or NODE_TAG_RE.fullmatch(node_tag) is None:
        raise ValueError("legacy bridge pins carry an invalid node_release.tag")
    if tuple(int(part) for part in node_tag[1:].split(".")) < (0, 8, 0):
        raise ValueError("legacy bridge pins must target a v0.8+ node release")
    if not isinstance(node_version, str) or node_version != node_tag.removeprefix("v"):
        raise ValueError("legacy bridge pins carry an invalid node_release.version")
    if not isinstance(node_commit, str) or SHA40_RE.fullmatch(node_commit) is None:
        raise ValueError("legacy bridge pins carry an invalid node_release.commit")
    for field, expected_name in (("manifest", "SHA256SUMS"), ("manifest_signature", "SHA256SUMS.sig")):
        entry = node_release.get(field)
        if not isinstance(entry, dict) or entry.get("name") != expected_name:
            raise ValueError(f"legacy bridge pins carry an invalid node_release.{field}")
        size = require_positive_int(entry.get("size"), f"node_release.{field}.size")
        if size > MAX_SIGNED_MANIFEST_BYTES:
            raise ValueError(f"node_release.{field}.size exceeds bound")
        if not isinstance(entry.get("sha256"), str) or SHA256_RE.fullmatch(entry["sha256"]) is None:
            raise ValueError(f"node_release.{field}.sha256 is invalid")
    return pins


def terminate_process_group(pgid: int) -> None:
    try:
        os.killpg(pgid, signal.SIGKILL)
    except ProcessLookupError:
        return
    except OSError as error:
        if error.errno == errno.ESRCH:
            return
        raise


def read_pipe_chunk(fd: int, size: int) -> bytes:
    return os.read(fd, size)


def run_bounded_command(
    cmd: list[str],
    *,
    timeout: float,
    env: dict[str, str],
    max_stdout_bytes: int,
    max_stderr_bytes: int,
    label: str,
) -> tuple[int, bytes, bytes]:
    if os.name != "posix" or not hasattr(os, "killpg") or not hasattr(os, "set_blocking"):
        raise OSError(f"{label} requires POSIX process-group and non-blocking pipe support")
    if timeout <= 0:
        raise ValueError(f"{label} timeout must be positive")
    if max_stdout_bytes <= 0 or max_stderr_bytes <= 0:
        raise ValueError(f"{label} output limits must be positive")
    selector = selectors.DefaultSelector()
    proc: subprocess.Popen[bytes] | None = None
    completed = False
    deadline = time.monotonic() + timeout
    try:
        proc = subprocess.Popen(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            env=env,
            start_new_session=True,
        )
        if proc.stdout is None or proc.stderr is None:
            raise OSError(f"{label} failed to open subprocess pipes")
        stdout_state: dict[str, object] = {
            "name": "stdout",
            "limit": max_stdout_bytes,
            "total": 0,
            "chunks": [],
        }
        stderr_state: dict[str, object] = {
            "name": "stderr",
            "limit": max_stderr_bytes,
            "total": 0,
            "chunks": [],
        }
        for stream, state in ((proc.stdout, stdout_state), (proc.stderr, stderr_state)):
            fd = stream.fileno()
            os.set_blocking(fd, False)
            selector.register(fd, selectors.EVENT_READ, data=state)
        while selector.get_map():
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(cmd, timeout)
            events = selector.select(timeout=remaining)
            if not events:
                if time.monotonic() >= deadline:
                    raise subprocess.TimeoutExpired(cmd, timeout)
                continue
            for key, _mask in events:
                state = key.data
                limit = int(state["limit"])
                total = int(state["total"])
                read_size = min(4096, limit + 1 - total)
                try:
                    chunk = read_pipe_chunk(key.fd, read_size)
                except BlockingIOError:
                    continue
                if not chunk:
                    selector.unregister(key.fd)
                    continue
                total += len(chunk)
                state["total"] = total
                if total > limit:
                    raise ValueError(f"{label} {state['name']} exceeded {limit} bytes")
                state["chunks"].append(chunk)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise subprocess.TimeoutExpired(cmd, timeout)
        returncode = proc.wait(timeout=remaining)
        completed = True
        return (
            returncode,
            b"".join(stdout_state["chunks"]),
            b"".join(stderr_state["chunks"]),
        )
    finally:
        cleanup_errors: list[str] = []
        try:
            selector.close()
        except OSError as error:
            cleanup_errors.append(f"selector close failed: {error}")
        if proc is not None:
            if not completed and proc.returncode is None:
                try:
                    terminate_process_group(proc.pid)
                except OSError as error:
                    cleanup_errors.append(f"process group termination failed: {error}")
            for stream_name, stream in (("stdout", proc.stdout), ("stderr", proc.stderr)):
                if stream is not None:
                    try:
                        stream.close()
                    except OSError as error:
                        cleanup_errors.append(f"{stream_name} close failed: {error}")
            if not completed and proc.returncode is None:
                try:
                    proc.wait(timeout=REAP_TIMEOUT_SECONDS)
                except (subprocess.TimeoutExpired, OSError) as error:
                    cleanup_errors.append(f"child reap failed: {error}")
        if cleanup_errors:
            raise OSError(f"{label} cleanup failed: {'; '.join(cleanup_errors)}")


def run_git(repo_root: Path, *args: str) -> str:
    returncode, stdout_bytes, stderr_bytes = run_bounded_command(
        ["git", "-C", str(repo_root), *args],
        timeout=60,
        env=sanitized_env(keep_tokens=False),
        max_stdout_bytes=MAX_SUBPROCESS_OUTPUT_BYTES,
        max_stderr_bytes=MAX_SUBPROCESS_OUTPUT_BYTES,
        label=f"git {args[0]}" if args else "git",
    )
    stdout = stdout_bytes.decode("utf-8", errors="replace")
    stderr = stderr_bytes.decode("utf-8", errors="replace")
    if returncode != 0:
        raise ValueError(f"git {' '.join(args)} failed: {stderr.strip()[-400:]}")
    return stdout.strip()


def verify_checkout_and_tag(repo_root: Path, tag: str) -> tuple[str, str]:
    head_commit = run_git(repo_root, "rev-parse", "HEAD")
    if SHA40_RE.fullmatch(head_commit) is None:
        raise ValueError("checkout HEAD is not a valid 40-hex commit")
    run_git(repo_root, "fetch", "--no-tags", "--depth=1", CANONICAL_GIT_URL, f"refs/tags/{tag}")
    tag_commit = run_git(repo_root, "rev-parse", "FETCH_HEAD^{commit}")
    if SHA40_RE.fullmatch(tag_commit) is None:
        raise ValueError(f"tag {tag} did not resolve to a valid commit")
    if tag_commit != head_commit:
        raise ValueError(
            f"checkout HEAD {head_commit} does not match published tag {tag} commit {tag_commit}"
        )
    return head_commit, tag_commit


def run_pin_release_check(repo_root: Path) -> None:
    script = repo_root / "scripts" / "legacy-bridge" / "pin-release.py"
    if script.is_symlink() or not script.is_file():
        raise ValueError("pin-release.py is missing or symlinked")
    returncode, stdout_bytes, stderr_bytes = run_bounded_command(
        [sys.executable, str(script), "--check"],
        timeout=120,
        env=sanitized_env(keep_tokens=True),
        max_stdout_bytes=MAX_SUBPROCESS_OUTPUT_BYTES,
        max_stderr_bytes=MAX_SUBPROCESS_OUTPUT_BYTES,
        label="pin-release.py --check",
    )
    if returncode != 0:
        detail = (
            stderr_bytes.decode("utf-8", errors="replace")
            or stdout_bytes.decode("utf-8", errors="replace")
        ).strip()[-400:]
        raise ValueError(f"pin-release.py --check failed: {detail}")


def fetch_api_json(url: str, attempts: int = 3) -> dict[str, object]:
    parsed_url = urlparse(url)
    if parsed_url.scheme != "https" or parsed_url.hostname != "api.github.com":
        raise ValueError(f"API metadata request must target api.github.com over HTTPS, got {url!r}")
    if not url.startswith(API_BASE + "/"):
        raise ValueError(f"API metadata request targets another repository: {url!r}")
    headers = {
        "User-Agent": "arc-legacy-bridge-published-canary",
        "Accept": "application/vnd.github+json",
    }
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    opener = urllib.request.build_opener(RejectMetadataRedirects())
    payload = b""
    for attempt in range(1, attempts + 1):
        request = urllib.request.Request(url, headers=headers)
        try:
            with opener.open(request, timeout=60) as response:
                payload = response.read(MAX_METADATA_BYTES + 1)
            break
        except urllib.error.HTTPError as error:
            if error.code < 500 or attempt == attempts:
                raise
        except TRANSIENT_HTTP_ERRORS:
            if attempt == attempts:
                raise
        time.sleep(attempt)
    if len(payload) > MAX_METADATA_BYTES:
        raise ValueError("GitHub API release metadata exceeds 4 MiB")
    parsed = json.loads(payload.decode("utf-8"))
    if not isinstance(parsed, dict):
        raise ValueError("GitHub API release metadata must be a JSON object")
    return parsed


def fetch_latest_release_with_retries(attempts: int = 3) -> dict[str, object]:
    for attempt in range(1, attempts + 1):
        try:
            return fetch_latest_release_metadata(attempts=1)
        except urllib.error.HTTPError as error:
            if error.code < 500 or attempt == attempts:
                raise
        except TRANSIENT_HTTP_ERRORS:
            if attempt == attempts:
                raise
        time.sleep(attempt)
    raise ValueError("failed to fetch GitHub latest release metadata")


def is_allowed_asset_download_url(url: str) -> bool:
    parsed = urlparse(url)
    try:
        port = parsed.port
    except ValueError:
        return False
    if (
        parsed.scheme != "https"
        or parsed.username is not None
        or parsed.password is not None
        or port not in (None, 443)
    ):
        return False
    host = (parsed.hostname or "").lower()
    if host == "github.com":
        return parsed.path.startswith(f"/{REPOSITORY}/releases/download/")
    suffix = ".githubusercontent.com"
    if not host.endswith(suffix):
        return False
    prefix = host[: -len(suffix)]
    return bool(prefix) and all(
        label
        and len(label) <= 63
        and label.isascii()
        and not label.startswith("-")
        and not label.endswith("-")
        and all(ch.isalnum() or ch == "-" for ch in label)
        for label in prefix.split(".")
    )


class SafeAssetRedirectHandler(urllib.request.HTTPRedirectHandler):
    def __init__(self, max_redirects: int = MAX_ASSET_REDIRECTS) -> None:
        super().__init__()
        self.max_redirects = max_redirects
        self.redirect_count = 0

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        self.redirect_count += 1
        if self.redirect_count > self.max_redirects:
            return None
        if not is_allowed_asset_download_url(newurl):
            return None
        redirected = super().redirect_request(req, fp, code, msg, headers, newurl)
        if redirected is None:
            return None
        for header_name in list(redirected.headers):
            if header_name.lower() in ("authorization", "cookie"):
                del redirected.headers[header_name]
        for header_name in list(redirected.unredirected_hdrs):
            if header_name.lower() in ("authorization", "cookie"):
                del redirected.unredirected_hdrs[header_name]
        return redirected


def download_anonymous_asset(
    url: str,
    expected_size: int,
    expected_sha256: str,
    max_bytes: int,
    attempts: int = 3,
) -> bytes:
    if not url.startswith(DOWNLOAD_BASE + "/"):
        raise ValueError(f"asset download must target {DOWNLOAD_BASE}, got {url!r}")
    if type(expected_size) is not int or expected_size <= 0 or expected_size > max_bytes:
        raise ValueError(f"asset expected_size {expected_size!r} exceeds bound {max_bytes}")
    if not isinstance(expected_sha256, str) or SHA256_RE.fullmatch(expected_sha256) is None:
        raise ValueError("asset expected_sha256 must be 64 lowercase hex characters")
    headers = {"User-Agent": "arc-legacy-bridge-published-canary"}
    payload = b""
    limit = min(max_bytes, expected_size)
    for attempt in range(1, attempts + 1):
        opener = urllib.request.build_opener(SafeAssetRedirectHandler())
        request = urllib.request.Request(url, headers=headers)
        try:
            with opener.open(request, timeout=120) as response:
                chunks: list[bytes] = []
                total = 0
                while True:
                    chunk = response.read(min(DOWNLOAD_CHUNK_BYTES, limit + 1 - total))
                    if not chunk:
                        break
                    total += len(chunk)
                    if total > limit:
                        raise ValueError(f"downloaded asset exceeded size bound for {url}")
                    chunks.append(chunk)
                payload = b"".join(chunks)
            break
        except urllib.error.HTTPError as error:
            if error.code < 500 or attempt == attempts:
                raise
        except TRANSIENT_HTTP_ERRORS:
            if attempt == attempts:
                raise
        time.sleep(attempt)
    if len(payload) != expected_size:
        raise ValueError(f"downloaded asset size {len(payload)} differs from expected {expected_size}")
    actual_sha256 = hashlib.sha256(payload).hexdigest()
    if actual_sha256 != expected_sha256:
        raise ValueError(f"downloaded asset digest {actual_sha256} differs from expected {expected_sha256}")
    return payload


def validate_published_bridge_release(
    release: dict[str, object],
    latest: dict[str, object],
    tag: str,
    head_commit: str,
    expected_linux_sha256: str,
) -> dict[str, dict[str, object]]:
    latest_tag = latest.get("tag_name")
    if not isinstance(latest_tag, str) or not latest_tag:
        raise ValueError("latest release metadata is missing tag_name")
    if latest_tag == tag:
        raise ValueError(f"release {tag} is already GitHub Latest; canary requires a non-Latest release")
    require_positive_int(release.get("id"), "release id")
    if release.get("tag_name") != tag:
        raise ValueError(f"release tag_name {release.get('tag_name')!r} differs from {tag!r}")
    if release.get("name") != tag:
        raise ValueError(f"bridge release title must equal exact tag {tag!r}, got {release.get('name')!r}")
    if release.get("draft") is not False:
        raise ValueError(f"release {tag} must not be a draft")
    if release.get("prerelease") is not False:
        raise ValueError(f"release {tag} must not be a prerelease")
    if release.get("immutable") is not True:
        raise ValueError(f"release {tag} must be immutable")
    author = release.get("author")
    if not isinstance(author, dict) or author.get("login") not in ALLOWED_PUBLISHERS:
        raise ValueError(f"release {tag} has an unexpected publisher")
    target_commitish = release.get("target_commitish")
    if target_commitish not in (head_commit, "main"):
        raise ValueError(
            f"release {tag} target_commitish {target_commitish!r} does not bind checkout commit {head_commit}"
        )
    raw_assets = release.get("assets")
    if not isinstance(raw_assets, list):
        raise ValueError(f"release {tag} assets must be an array")
    assets: dict[str, dict[str, object]] = {}
    seen_ids: set[int] = set()
    for index, raw in enumerate(raw_assets):
        if not isinstance(raw, dict):
            raise ValueError(f"release asset {index} must be an object")
        name = raw.get("name")
        if not isinstance(name, str) or not name:
            raise ValueError(f"release asset {index} has an invalid name")
        if name in assets:
            raise ValueError(f"duplicate release asset: {name}")
        if name not in EXPECTED_RELEASE_ASSETS:
            raise ValueError(f"unexpected bridge release asset: {name}")
        asset_id = require_positive_int(raw.get("id"), f"asset {name} id")
        if asset_id in seen_ids:
            raise ValueError(f"duplicate release asset id: {asset_id}")
        seen_ids.add(asset_id)
        size = require_positive_int(raw.get("size"), f"asset {name} size")
        limit = asset_size_limit(name)
        if size > limit:
            raise ValueError(f"asset {name} size {size} exceeds bound {limit}")
        if raw.get("state") != "uploaded":
            raise ValueError(f"asset {name} is not uploaded")
        uploader = raw.get("uploader")
        if not isinstance(uploader, dict) or uploader.get("login") not in ALLOWED_PUBLISHERS:
            raise ValueError(f"asset {name} has an unexpected uploader")
        digest = raw.get("digest")
        if not isinstance(digest, str) or not digest.startswith("sha256:"):
            raise ValueError(f"asset {name} lacks a GitHub sha256 digest")
        sha256 = digest.removeprefix("sha256:")
        if SHA256_RE.fullmatch(sha256) is None:
            raise ValueError(f"asset {name} has a malformed sha256 digest")
        expected_url = f"{DOWNLOAD_BASE}/{tag}/{name}"
        if raw.get("browser_download_url") != expected_url:
            raise ValueError(f"asset {name} download URL differs from {expected_url}")
        assets[name] = {
            "id": asset_id,
            "name": name,
            "size": size,
            "sha256": sha256,
            "url": expected_url,
        }
    if set(assets) != EXPECTED_RELEASE_ASSETS:
        missing = sorted(EXPECTED_RELEASE_ASSETS - set(assets))
        raise ValueError(f"bridge release {tag} is missing required assets: {missing}")
    if assets[LINUX_ASSET]["sha256"] != expected_linux_sha256:
        raise ValueError(
            f"published {LINUX_ASSET} digest {assets[LINUX_ASSET]['sha256']} differs from expected {expected_linux_sha256}"
        )
    return dict(sorted(assets.items()))


def parse_checksums_manifest(
    raw: bytes,
    expected_entries: frozenset[str],
    *,
    header_lines: list[str] | None = None,
    exact_entries: bool = True,
) -> dict[str, str]:
    if b"\r" in raw:
        raise ValueError("SHA256SUMS must use LF line endings")
    lines = raw.decode("utf-8").splitlines()
    if header_lines is not None:
        if lines[: len(header_lines)] != header_lines:
            raise ValueError("signed manifest header differs from expected release identity")
        body = lines[len(header_lines) :]
    else:
        body = lines
    if not body:
        raise ValueError("SHA256SUMS contains no checksum records")
    records: dict[str, str] = {}
    for line in body:
        match = CHECKSUM_LINE_RE.fullmatch(line)
        if match is None:
            raise ValueError(f"malformed SHA256SUMS record: {line!r}")
        digest, name = match.group(1), match.group(2)
        if name in records:
            raise ValueError(f"duplicate SHA256SUMS entry: {name}")
        records[name] = digest
    if exact_entries:
        if set(records) != expected_entries:
            missing = sorted(expected_entries - set(records))
            extra = sorted(set(records) - expected_entries)
            raise ValueError(f"SHA256SUMS entries mismatch: missing={missing}, extra={extra}")
    elif not expected_entries <= set(records):
        missing = sorted(expected_entries - set(records))
        raise ValueError(f"signed SHA256SUMS is missing required entries: {missing}")
    return records


def load_pin_release_module(repo_root: Path):
    script = repo_root / "scripts" / "legacy-bridge" / "pin-release.py"
    if script.is_symlink() or not script.is_file():
        raise ValueError("pin-release.py is missing or symlinked")
    spec = importlib.util.spec_from_file_location("arc_pin_release_verifier", script)
    if spec is None or spec.loader is None:
        raise ValueError("cannot load pin-release.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def fetch_signed_node_latest_sha256(
    repo_root: Path,
    pins: dict[str, object],
    pin_release_module=None,
) -> str:
    verifier = pin_release_module if pin_release_module is not None else load_pin_release_module(repo_root)
    node_release = pins["node_release"]
    node_tag = str(node_release["tag"])
    node_commit = str(node_release["commit"])
    manifest_pin = node_release["manifest"]
    signature_pin = node_release["manifest_signature"]
    manifest_bytes = download_anonymous_asset(
        f"{DOWNLOAD_BASE}/{node_tag}/{manifest_pin['name']}",
        int(manifest_pin["size"]),
        str(manifest_pin["sha256"]),
        MAX_SIGNED_MANIFEST_BYTES,
    )
    signature_bytes = download_anonymous_asset(
        f"{DOWNLOAD_BASE}/{node_tag}/{signature_pin['name']}",
        int(signature_pin["size"]),
        str(signature_pin["sha256"]),
        MAX_SIGNED_MANIFEST_BYTES,
    )
    verifier.verify_manifest(manifest_bytes, signature_bytes, verifier.release_key())
    header = [
        "# ARC release manifest v1",
        f"# repository={REPOSITORY}",
        f"# tag={node_tag}",
        f"# commit={node_commit}",
    ]
    records = parse_checksums_manifest(
        manifest_bytes,
        frozenset({LATEST_JSON_ASSET}),
        header_lines=header,
        exact_entries=False,
    )
    return records[LATEST_JSON_ASSET]


def verify_downloaded_launcher(
    binary_path: Path,
    expected_bridge_version: str,
    expected_node_version: str,
) -> tuple[str, str]:
    if binary_path.is_symlink() or not binary_path.is_file():
        raise ValueError("downloaded launcher is missing or symlinked")
    resolved = binary_path.resolve()
    clean_env = sanitized_env(keep_tokens=False)
    file_code, file_stdout, _ = run_bounded_command(
        ["file", "--", str(resolved)],
        timeout=30,
        env=clean_env,
        max_stdout_bytes=MAX_PROBE_OUTPUT_BYTES,
        max_stderr_bytes=MAX_PROBE_OUTPUT_BYTES,
        label="file inspection",
    )
    if file_code != 0:
        raise ValueError("file inspection of published launcher failed")
    file_output = file_stdout.decode("utf-8", errors="replace").strip()
    if not re.search(r"statically linked|static-pie linked", file_output):
        raise ValueError(f"published Linux launcher is not statically linked: {file_output}")
    version_code, version_stdout, _ = run_bounded_command(
        [str(resolved), "--version"],
        timeout=30,
        env=clean_env,
        max_stdout_bytes=MAX_PROBE_OUTPUT_BYTES,
        max_stderr_bytes=MAX_PROBE_OUTPUT_BYTES,
        label="published launcher --version",
    )
    if version_code != 0:
        raise ValueError("published launcher --version check failed")
    version_output = version_stdout.decode("utf-8", errors="replace").rstrip("\r\n")
    expected_version_line = (
        f"arc-node {expected_bridge_version} "
        f"(ARC legacy bridge; starts arc-node {expected_node_version})"
    )
    if version_output != expected_version_line:
        raise ValueError(
            f"published launcher --version {version_output!r} differs from expected {expected_version_line!r}"
        )
    return file_output, version_output


def prepare_published_canary(
    *,
    repo_root: Path,
    pins_path: Path,
    tag: str,
    expected_linux_sha256: str,
    out_binary: Path,
    receipt_path: Path,
    disallow_macos: bool = False,
) -> dict[str, object]:
    if disallow_macos:
        raise ValueError("published canary mode cannot be combined with macos=true")
    tag, expected_linux_sha256 = validate_tag_and_digest(tag, expected_linux_sha256)
    reject_unsafe_output_path(out_binary, "out_binary")
    reject_unsafe_output_path(receipt_path, "receipt")
    pins = load_pins(pins_path)
    bridge_version = str(pins["bridge_version"])
    expected_node_version = str(pins["node_release"]["version"])
    if tag != "v" + bridge_version:
        raise ValueError(
            f"published_bridge_tag {tag} does not match checked-in pins bridge_version v{bridge_version}"
        )
    head_commit, tag_commit = verify_checkout_and_tag(repo_root, tag)
    run_pin_release_check(repo_root)
    release = fetch_api_json(f"{API_BASE}/releases/tags/{tag}")
    latest = fetch_latest_release_with_retries()
    scrub_tokens_from_process()
    assets = validate_published_bridge_release(
        release,
        latest,
        tag,
        head_commit,
        expected_linux_sha256,
    )
    signed_latest_sha256 = fetch_signed_node_latest_sha256(repo_root, pins)
    if assets[LATEST_JSON_ASSET]["sha256"] != signed_latest_sha256:
        raise ValueError(
            f"published bridge {LATEST_JSON_ASSET} digest {assets[LATEST_JSON_ASSET]['sha256']} "
            f"differs from signed node release digest {signed_latest_sha256}"
        )
    checksums_asset = assets[CHECKSUMS_ASSET]
    checksums_bytes = download_anonymous_asset(
        str(checksums_asset["url"]),
        int(checksums_asset["size"]),
        str(checksums_asset["sha256"]),
        MAX_BRIDGE_CHECKSUMS_BYTES,
    )
    bridge_checksums = parse_checksums_manifest(
        checksums_bytes,
        EXPECTED_MANIFEST_ENTRIES,
        exact_entries=True,
    )
    for name in EXPECTED_MANIFEST_ENTRIES:
        if bridge_checksums[name] != assets[name]["sha256"]:
            raise ValueError(
                f"published SHA256SUMS digest for {name} differs from GitHub release asset digest"
            )
    if bridge_checksums[LINUX_ASSET] != expected_linux_sha256:
        raise ValueError("published SHA256SUMS Linux digest differs from expected_linux_sha256")
    if bridge_checksums[LATEST_JSON_ASSET] != signed_latest_sha256:
        raise ValueError("published SHA256SUMS latest.json digest differs from signed node release")
    latest_json_asset = assets[LATEST_JSON_ASSET]
    download_anonymous_asset(
        str(latest_json_asset["url"]),
        int(latest_json_asset["size"]),
        signed_latest_sha256,
        MAX_LATEST_JSON_BYTES,
    )
    linux_asset = assets[LINUX_ASSET]
    linux_bytes = download_anonymous_asset(
        str(linux_asset["url"]),
        int(linux_asset["size"]),
        expected_linux_sha256,
        MAX_LAUNCHER_BYTES,
    )
    write_regular_file_exclusive(out_binary, linux_bytes, 0o755, "out_binary")
    verified_and_recorded = False
    try:
        file_output, version_output = verify_downloaded_launcher(
            out_binary,
            bridge_version,
            expected_node_version,
        )
        receipt: dict[str, object] = {
            "schema": "arc.legacy-bridge.published-canary.v1",
            "repository": REPOSITORY,
            "source_build_used": False,
            "bridge_tag": tag,
            "bridge_version": bridge_version,
            "head_commit": head_commit,
            "tag_commit": tag_commit,
            "release_id": release["id"],
            "release_name": release["name"],
            "release_author": release["author"]["login"],
            "release_immutable": release["immutable"],
            "latest_tag_before": latest["tag_name"],
            "pinned_node_tag": pins["node_release"]["tag"],
            "pinned_node_commit": pins["node_release"]["commit"],
            "linux_asset": {
                "name": LINUX_ASSET,
                "id": linux_asset["id"],
                "size": linux_asset["size"],
                "sha256": expected_linux_sha256,
                "url": linux_asset["url"],
                "file_output": file_output,
                "version_output": version_output,
            },
            "latest_json_asset": {
                "name": LATEST_JSON_ASSET,
                "id": latest_json_asset["id"],
                "size": latest_json_asset["size"],
                "sha256": signed_latest_sha256,
                "matches_signed_node_manifest": True,
            },
            "checksums_asset": {
                "name": CHECKSUMS_ASSET,
                "id": checksums_asset["id"],
                "size": checksums_asset["size"],
                "sha256": checksums_asset["sha256"],
            },
            "release_assets": {
                name: {"id": item["id"], "size": item["size"], "sha256": item["sha256"]}
                for name, item in assets.items()
            },
        }
        encoded_receipt = (json.dumps(receipt, indent=2, sort_keys=True) + "\n").encode("utf-8")
        write_regular_file_exclusive(receipt_path, encoded_receipt, 0o600, "receipt")
        verified_and_recorded = True
    finally:
        if not verified_and_recorded:
            try:
                out_binary.unlink()
            except OSError:
                pass
    return receipt


def redact_tokens(message: str, secrets: tuple[str, ...]) -> str:
    sanitized = message
    for secret in secrets:
        if secret:
            sanitized = sanitized.replace(secret, "<redacted>")
    return sanitized[:1000]


def write_error_diagnostic(
    error_out: Path | None,
    tag: str,
    message: str,
    secrets: tuple[str, ...] = (),
) -> None:
    if error_out is None:
        return
    sanitized = redact_tokens(message, secrets)
    payload = (
        json.dumps(
            {
                "schema": "arc.legacy-bridge.published-canary-error.v1",
                "status": "error",
                "source_build_used": False,
                "bridge_tag": redact_tokens(tag, secrets)[:64],
                "error": sanitized,
            },
            indent=2,
            sort_keys=True,
        )
        + "\n"
    ).encode("utf-8")
    try:
        write_regular_file_exclusive(error_out, payload, 0o600, "error_out")
    except (OSError, ValueError):
        pass


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--pins", type=Path, required=True)
    parser.add_argument("--tag", required=True)
    parser.add_argument("--expected-linux-sha256", required=True)
    parser.add_argument("--out-binary", type=Path, required=True)
    parser.add_argument("--receipt", type=Path, required=True)
    parser.add_argument("--error-out", type=Path)
    parser.add_argument("--macos-input", default="false")
    args = parser.parse_args()
    secrets = tuple(value for name in TOKEN_ENV_NAMES if (value := os.environ.get(name)))
    try:
        normalized_macos = args.macos_input.strip().lower()
        if normalized_macos not in ("", "false", "true"):
            raise ValueError(f"unexpected macos input value: {args.macos_input!r}")
        receipt = prepare_published_canary(
            repo_root=args.repo,
            pins_path=args.pins,
            tag=args.tag,
            expected_linux_sha256=args.expected_linux_sha256,
            out_binary=args.out_binary,
            receipt_path=args.receipt,
            disallow_macos=(normalized_macos == "true"),
        )
    except SystemExit as exc:
        if exc.code in (0, None):
            return 0
        message = redact_tokens(f"SystemExit: {exc.code}", secrets)
        write_error_diagnostic(args.error_out, args.tag, message, secrets)
        print(f"PUBLISHED CANARY FAILURE: {message}", file=sys.stderr)
        return 1
    except (
        ValueError,
        OSError,
        subprocess.SubprocessError,
        urllib.error.URLError,
        http.client.HTTPException,
        json.JSONDecodeError,
    ) as exc:
        message = redact_tokens(f"{type(exc).__name__}: {exc}", secrets)
        write_error_diagnostic(args.error_out, args.tag, message, secrets)
        print(f"PUBLISHED CANARY FAILURE: {message}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "verified": True,
                "source_build_used": False,
                "bridge_tag": receipt["bridge_tag"],
                "release_id": receipt["release_id"],
                "latest_tag_before": receipt["latest_tag_before"],
                "linux_sha256": receipt["linux_asset"]["sha256"],
                "latest_json_matches_signed_node_manifest": True,
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
