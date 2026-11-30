#!/usr/bin/env python3
"""Generate or check crates/arc-legacy-bridge/pins/active.json.

The bridge installs exactly one v0.8 release. This tool derives every pin
from that release's public GitHub metadata and its owner-signed SHA256SUMS,
never from memory:

1. The release must be published, non-draft, non-prerelease, immutable, and
   authored by github-actions[bot] (what the v0.8 installers require).
2. SHA256SUMS.sig must verify with `ssh-keygen -Y verify` for principal
   `arc-release`, namespace `arc-release-manifest-v1`, and the release key
   that install.sh embeds; the manifest header must name the repository,
   the exact tag, and the tag's commit.
3. Each pinned asset's manifest digest must equal GitHub's own asset digest.
4. `worker_names_privacy_safe` is true only if the tag's arc-node no longer
   registers workers under "name (hostname)" (PR #134).
5. The community RPC origins and shard worker pins come from the tag's
   install.sh, and the model pin from the tag's arc-node TESTNET_MODEL_SHA256.

Usage:
  pin-release.py --tag v0.8.13 --write       # regenerate the pin file only
  pin-release.py --check                     # recompute and compare (CI)
  pin-release.py --resolve-desktop-tag       # derive or validate desktop_tag
  pin-release.py --assemble-handoff ...      # assemble verified handoff outputs
"""

from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import os
import re
import subprocess
import sys
import tempfile
from urllib.parse import urlparse
import urllib.request
from pathlib import Path

REPOSITORY = "FerrumVir/arc-chain"
DOWNLOAD_BASE = f"https://github.com/{REPOSITORY}/releases/download"
REPO_ROOT = Path(__file__).resolve().parents[2]
PINS = REPO_ROOT / "crates" / "arc-legacy-bridge" / "pins" / "active.json"
SIGNER = "arc-release"
NAMESPACE = "arc-release-manifest-v1"
PLATFORM_ASSETS = [
    "arc-cli-linux-arm64",
    "arc-cli-linux-x86_64",
    "arc-cli-macos-arm64",
    "arc-cli-macos-x86_64",
    "arc-cli-windows-x86_64.exe",
    "arc-node-linux-arm64",
    "arc-node-linux-x86_64",
    "arc-node-macos-arm64",
    "arc-node-macos-x86_64",
    "arc-node-windows-x86_64.exe",
    "genesis.toml",
    "testnet-seeds.txt",
]
HOSTNAME_REGISTRATION = 'format!("{} ({})", public_node_name_c, hostname_c)'
MODEL_SIZE = 4_081_004_224
SHARD_REQUIRED_ADMITTED_LAYERS_FLOOR = 6
TOKEN_ENV_NAMES = ("GH_TOKEN", "GITHUB_TOKEN")
MAX_METADATA_BYTES = 4 * 1024 * 1024
MAX_MANIFEST_BYTES = 1024 * 1024
MAX_SIGNATURE_BYTES = 64 * 1024
MAX_ASSET_REDIRECTS = 5
DOWNLOAD_CHUNK_BYTES = 64 * 1024
GIT_TIMEOUT_SECONDS = 60
VERIFY_TIMEOUT_SECONDS = 30
SEMVER_RE = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\Z")
SHA40_RE = re.compile(r"[0-9a-f]{40}\Z")
HANDOFF_LAUNCHER_ASSETS = (
    "arc-node-linux-aarch64",
    "arc-node-linux-x86_64",
    "arc-node-macos-arm64",
    "arc-node-macos-x86_64",
    "arc-node-windows-x86_64.exe",
)
HANDOFF_REQUIRED_ASSETS = frozenset((*HANDOFF_LAUNCHER_ASSETS, "latest.json"))
DESKTOP_UPDATER_PLATFORMS = (
    "darwin-aarch64",
    "darwin-x86_64",
    "linux-x86_64",
    "windows-x86_64",
)


def env_without_tokens() -> dict[str, str]:
    env = dict(os.environ)
    for name in TOKEN_ENV_NAMES:
        env.pop(name, None)
    return env


def scrub_tokens() -> None:
    for name in TOKEN_ENV_NAMES:
        os.environ.pop(name, None)


def is_allowed_download_url(url: str) -> bool:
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
        if not is_allowed_download_url(newurl):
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


def fetch(url: str, max_bytes: int = MAX_MANIFEST_BYTES) -> bytes:
    if not url.startswith(DOWNLOAD_BASE + "/"):
        raise ValueError(f"Release asset download must target {DOWNLOAD_BASE}, got {url!r}")
    if type(max_bytes) is not int or max_bytes <= 0:
        raise ValueError("max_bytes must be a positive integer")
    request = urllib.request.Request(url, headers={"User-Agent": "arc-legacy-bridge-pin-release"})
    opener = urllib.request.build_opener(SafeAssetRedirectHandler())
    chunks: list[bytes] = []
    total = 0
    with opener.open(request, timeout=60) as response:
        while True:
            chunk = response.read(min(DOWNLOAD_CHUNK_BYTES, max_bytes + 1 - total))
            if not chunk:
                break
            total += len(chunk)
            if total > max_bytes:
                raise ValueError(f"Release asset exceeds {max_bytes} bytes: {url}")
            chunks.append(chunk)
    return b"".join(chunks)


class RejectMetadataRedirects(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def release_metadata(tag: str) -> dict:
    headers = {"User-Agent": "arc-legacy-bridge-pin-release", "Accept": "application/vnd.github+json"}
    token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(
        f"https://api.github.com/repos/{REPOSITORY}/releases/tags/{tag}",
        headers=headers,
    )
    opener = urllib.request.build_opener(RejectMetadataRedirects())
    with opener.open(request, timeout=60) as response:
        payload = response.read(MAX_METADATA_BYTES + 1)
    if len(payload) > MAX_METADATA_BYTES:
        raise ValueError("Release metadata exceeds 4 MiB; inspect the release assets before pinning")
    return json.loads(payload)


def git_show(tag: str, path: str) -> str:
    return subprocess.run(
        ["git", "-C", str(REPO_ROOT), "show", f"{tag}:{path}"],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=GIT_TIMEOUT_SECONDS,
        env=env_without_tokens(),
        check=True,
    ).stdout


def release_key() -> str:
    install = (REPO_ROOT / "install.sh").read_text(encoding="utf-8")
    match = re.search(
        r"'arc-release namespaces=\"arc-release-manifest-v1\" (ssh-ed25519 [A-Za-z0-9+/=]+) arc-release-manifest-v1'",
        install,
    )
    if not match:
        raise SystemExit("install.sh no longer embeds the release-manifest key")
    return match.group(1)


def verify_manifest(manifest: bytes, signature: bytes, key: str) -> None:
    with tempfile.TemporaryDirectory() as scratch:
        root = Path(scratch)
        (root / "allowed").write_text(f'{SIGNER} namespaces="{NAMESPACE}" {key} {NAMESPACE}\n', encoding="utf-8")
        (root / "SHA256SUMS.sig").write_bytes(signature)
        result = subprocess.run(
            [
                "ssh-keygen", "-Y", "verify", "-f", str(root / "allowed"), "-I", SIGNER,
                "-n", NAMESPACE, "-s", str(root / "SHA256SUMS.sig"),
            ],
            input=manifest,
            capture_output=True,
            timeout=VERIFY_TIMEOUT_SECONDS,
            env=env_without_tokens(),
        )
        if result.returncode != 0:
            raise SystemExit(f"SHA256SUMS.sig does not verify: {result.stderr.decode(errors='replace')}")


def is_valid_port(port: str) -> bool:
    return (
        bool(port)
        and not port.startswith("0")
        and port.isascii()
        and port.isdigit()
        and 1 <= int(port) <= 65535
    )


def is_valid_host(host: str) -> bool:
    if not host or host.startswith(".") or host.endswith(".") or ".." in host or not host.isascii():
        return False
    if all(ch.isdigit() or ch == "." for ch in host):
        try:
            ipaddress.IPv4Address(host)
            return True
        except ValueError:
            return False
    for label in host.split("."):
        if not label or len(label) > 63 or label.startswith("-") or label.endswith("-"):
            return False
        if not all(ch.isalnum() or ch == "-" for ch in label):
            return False
    return True


def is_valid_https_origin(origin: str) -> bool:
    if not origin.startswith("https://"):
        return False
    authority = origin[len("https://"):]
    if not authority or any(ord(ch) < 33 or ord(ch) == 127 or ch in "/?#@\\" for ch in authority):
        return False
    if authority.startswith("["):
        if "]" not in authority:
            return False
        address, after = authority[1:].split("]", 1)
        try:
            ipaddress.IPv6Address(address)
        except ValueError:
            return False
        if not after:
            return True
        if not after.startswith(":"):
            return False
        return is_valid_port(after[1:])
    if ":" in authority:
        host, port = authority.split(":", 1)
        if ":" in port:
            return False
        return is_valid_host(host) and is_valid_port(port)
    return is_valid_host(authority)


def is_nonzero_lower_hex(value: str, length: int) -> bool:
    return (
        len(value) == length
        and all(ch in "0123456789abcdef" for ch in value)
        and any(ch != "0" for ch in value)
    )


def extract_shell_assignment(install_text: str, name: str, tag: str) -> str:
    matches = re.findall(rf"^{re.escape(name)}=([^\r\n]+)$", install_text, re.MULTILINE)
    if len(matches) != 1:
        raise ValueError(f"{tag}: install.sh must define {name} exactly once (found {len(matches)})")
    value = matches[0]
    if len(value) >= 2 and value[0] == value[-1] and value[0] in ("'", '"'):
        value = value[1:-1]
    return value


def parse_shard_worker_pin(install_text: str, tag: str) -> dict:
    coordinator_url = extract_shell_assignment(install_text, "SHARD_COORDINATOR_URL", tag)
    coordinator_id = extract_shell_assignment(install_text, "SHARD_COORDINATOR_ID", tag)
    transaction_domain = extract_shell_assignment(install_text, "SHARD_TRANSACTION_DOMAIN", tag)
    expected_model_id = extract_shell_assignment(install_text, "SHARD_EXPECTED_MODEL_ID", tag)
    raw_layers = extract_shell_assignment(install_text, "SHARD_REQUIRED_ADMITTED_LAYERS", tag)

    if not is_valid_https_origin(coordinator_url):
        raise ValueError(f"{tag}: invalid SHARD_COORDINATOR_URL {coordinator_url!r}")
    for field_name, digest in (
        ("SHARD_COORDINATOR_ID", coordinator_id),
        ("SHARD_TRANSACTION_DOMAIN", transaction_domain),
        ("SHARD_EXPECTED_MODEL_ID", expected_model_id),
    ):
        if not is_nonzero_lower_hex(digest, 64):
            raise ValueError(f"{tag}: invalid {field_name} {digest!r}")
    if (
        not raw_layers.isascii()
        or not raw_layers.isdigit()
        or (len(raw_layers) > 1 and raw_layers.startswith("0"))
    ):
        raise ValueError(f"{tag}: invalid SHARD_REQUIRED_ADMITTED_LAYERS {raw_layers!r}")
    required_layers = int(raw_layers)
    if required_layers < SHARD_REQUIRED_ADMITTED_LAYERS_FLOOR:
        raise ValueError(
            f"{tag}: SHARD_REQUIRED_ADMITTED_LAYERS={required_layers} is below floor {SHARD_REQUIRED_ADMITTED_LAYERS_FLOOR}"
        )
    return {
        "coordinator_url": coordinator_url,
        "coordinator_id": coordinator_id,
        "transaction_domain": transaction_domain,
        "expected_model_id": expected_model_id,
        "required_admitted_layers": required_layers,
    }


def shard_worker_pin(tag: str) -> dict:
    try:
        return parse_shard_worker_pin(git_show(tag, "install.sh"), tag)
    except ValueError as error:
        raise SystemExit(str(error)) from error


def community_origins(tag: str) -> list[str]:
    install = git_show(tag, "install.sh")
    block = re.search(r"COMMUNITY_RPC_ORIGINS=\(\n(.*?)\n\)", install, re.S)
    if not block:
        raise SystemExit(f"{tag}: install.sh has no COMMUNITY_RPC_ORIGINS block")
    origins = [line.strip() for line in block.group(1).splitlines() if line.strip()]
    if not origins or not all(origin.startswith("https://") for origin in origins):
        raise SystemExit(f"{tag}: unexpected community origins {origins}")
    return origins


def model_pin(tag: str, previous: dict | None) -> dict:
    main = git_show(tag, "crates/arc-node/src/main.rs")
    sha = re.search(r'const TESTNET_MODEL_SHA256: &str =\s*"([0-9a-f]{64})"', main)
    url = re.search(r'const DEFAULT_MODEL_SOURCES: &\[&str\] = &\[\s*"(https://[^"]+)"', main)
    if not sha or not url:
        raise SystemExit(f"{tag}: arc-node no longer declares its pinned model")
    pin = {
        "file_name": url.group(1).rsplit("/", 1)[1],
        "sha256": sha.group(1),
        "size": MODEL_SIZE,
        "url": url.group(1),
    }
    if previous and previous.get("sha256") == pin["sha256"]:
        pin["size"] = previous["size"]
    return pin


def build_pins(tag: str, bridge_version: str, previous: dict | None) -> dict:
    release = release_metadata(tag)
    scrub_tokens()
    problems = []
    if release.get("draft") or release.get("prerelease"):
        problems.append("draft or prerelease")
    if release.get("immutable") is not True:
        problems.append("not immutable")
    if (release.get("author") or {}).get("login") != "github-actions[bot]":
        problems.append("not authored by github-actions[bot]")
    if problems:
        raise SystemExit(f"{tag} cannot be pinned: {', '.join(problems)}")
    assets = {asset["name"]: asset for asset in release["assets"]}
    base = f"https://github.com/{REPOSITORY}/releases/download/{tag}"
    manifest = fetch(f"{base}/SHA256SUMS", max_bytes=MAX_MANIFEST_BYTES)
    signature = fetch(f"{base}/SHA256SUMS.sig", max_bytes=MAX_SIGNATURE_BYTES)
    verify_manifest(manifest, signature, release_key())
    lines = manifest.decode("utf-8").splitlines()
    commit = subprocess.run(
        ["git", "-C", str(REPO_ROOT), "rev-list", "-n", "1", tag],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=GIT_TIMEOUT_SECONDS,
        env=env_without_tokens(),
        check=True,
    ).stdout.strip()
    expected_header = ["# ARC release manifest v1", f"# repository={REPOSITORY}", f"# tag={tag}", f"# commit={commit}"]
    if lines[:4] != expected_header:
        raise SystemExit(f"{tag}: manifest header {lines[:4]} != {expected_header}")
    digests = dict(reversed(line.split("  ", 1)) for line in lines[4:])
    pinned_assets = {}
    for name in PLATFORM_ASSETS:
        asset = assets.get(name)
        if asset is None or name not in digests:
            raise SystemExit(f"{tag}: {name} is missing from the release or its manifest")
        if asset.get("digest") != f"sha256:{digests[name]}":
            raise SystemExit(f"{tag}: GitHub's digest for {name} differs from the signed manifest")
        pinned_assets[name] = {"sha256": digests[name], "size": asset["size"]}
    privacy_safe = HOSTNAME_REGISTRATION not in git_show(tag, "crates/arc-node/src/main.rs")
    return {
        "schema": "arc.legacy-bridge.pins.v1",
        "bridge_version": bridge_version,
        "repository": REPOSITORY,
        "node_release": {
            "tag": tag,
            "version": tag.removeprefix("v"),
            "commit": commit,
            "manifest": {"name": "SHA256SUMS", "sha256": hashlib.sha256(manifest).hexdigest(), "size": len(manifest)},
            "manifest_signature": {
                "name": "SHA256SUMS.sig",
                "sha256": hashlib.sha256(signature).hexdigest(),
                "size": len(signature),
            },
            "worker_names_privacy_safe": privacy_safe,
            "assets": pinned_assets,
        },
        "manifest_signer": {"principal": SIGNER, "namespace": NAMESPACE, "public_key": release_key()},
        "community_rpc_origins": community_origins(tag),
        "model": model_pin(tag, (previous or {}).get("model")),
        "shard_worker": shard_worker_pin(tag),
    }


def parse_strict_semver(version: object, label: str) -> tuple[int, int, int]:
    if not isinstance(version, str):
        raise ValueError(f"{label} must be a strict X.Y.Z version string, got {version!r}")
    match = SEMVER_RE.fullmatch(version)
    if match is None:
        raise ValueError(f"{label} must be a strict X.Y.Z version string, got {version!r}")
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def validate_v08_tag(tag: object, label: str) -> str:
    if not isinstance(tag, str) or not tag.startswith("v"):
        raise ValueError(f"{label} must be an exact v0.8+ release tag, got {tag!r}")
    parsed = parse_strict_semver(tag[1:], label)
    if parsed < (0, 8, 0):
        raise ValueError(f"{label} must target a v0.8+ release, got {tag!r}")
    return tag


def load_handoff_pins(pins_path: Path) -> dict:
    if pins_path.is_symlink() or not pins_path.is_file():
        raise ValueError(f"{pins_path} must be a regular file")
    if pins_path.stat().st_size > MAX_MANIFEST_BYTES:
        raise ValueError(f"{pins_path} exceeds {MAX_MANIFEST_BYTES} bytes")
    pins = json.loads(pins_path.read_text(encoding="utf-8"))
    if not isinstance(pins, dict):
        raise ValueError(f"{pins_path} must contain a JSON object")
    if pins.get("schema") != "arc.legacy-bridge.pins.v1":
        raise ValueError(f"{pins_path} has unexpected schema {pins.get('schema')!r}")
    if pins.get("repository") != REPOSITORY:
        raise ValueError(f"{pins_path} targets another repository {pins.get('repository')!r}")
    bridge_version = pins.get("bridge_version")
    parsed_bridge = parse_strict_semver(bridge_version, "bridge_version")
    if parsed_bridge < (0, 7, 12) or parsed_bridge >= (0, 8, 0):
        raise ValueError(f"bridge_version must be a v0.7.12+ pre-0.8 version, got {bridge_version!r}")
    node_release = pins.get("node_release")
    if not isinstance(node_release, dict):
        raise ValueError(f"{pins_path} is missing node_release")
    node_tag = validate_v08_tag(node_release.get("tag"), "node_release.tag")
    node_version = node_release.get("version")
    if not isinstance(node_version, str) or node_version != node_tag.removeprefix("v"):
        raise ValueError(
            f"node_release.version {node_version!r} does not match node_release.tag {node_tag!r}"
        )
    node_commit = node_release.get("commit")
    if not isinstance(node_commit, str) or SHA40_RE.fullmatch(node_commit) is None:
        raise ValueError(f"node_release.commit must be 40 lowercase hex characters, got {node_commit!r}")
    if type(node_release.get("worker_names_privacy_safe")) is not bool:
        raise ValueError("node_release.worker_names_privacy_safe must be a boolean")
    return pins


def resolve_desktop_tag(pins_path: Path, requested_tag: str | None = None) -> str:
    pins = load_handoff_pins(pins_path)
    pinned_tag = pins["node_release"]["tag"]
    if requested_tag is None or requested_tag == "":
        return pinned_tag
    validated = validate_v08_tag(requested_tag, "desktop_tag")
    if validated != pinned_tag:
        raise ValueError(
            f"requested desktop_tag {validated} differs from pinned node release {pinned_tag} in {pins_path.name}; "
            f"repin crates/arc-legacy-bridge/pins/active.json to {validated} before running handoff "
            f"or dispatch with desktop_tag={pinned_tag}"
        )
    return validated


def parse_strict_bool_flag(raw: str, label: str) -> bool:
    if raw == "true":
        return True
    if raw == "false":
        return False
    raise ValueError(f"{label} must be 'true' or 'false', got {raw!r}")


def validate_desktop_latest_manifest(desktop: object, pinned_tag: str, pinned_version: str) -> tuple[str, str]:
    if not isinstance(desktop, dict):
        raise ValueError("desktop latest.json must contain a JSON object")
    raw_version = desktop.get("version")
    if not isinstance(raw_version, str):
        raise ValueError(f"desktop latest.json version must be a string, got {raw_version!r}")
    desktop_tag = validate_v08_tag("v" + raw_version, "desktop latest.json version")
    if desktop_tag != pinned_tag or raw_version != pinned_version:
        raise ValueError(
            f"desktop release {desktop_tag} differs from pinned node release {pinned_tag}; "
            f"repin crates/arc-legacy-bridge/pins/active.json to {desktop_tag} "
            f"or assemble with desktop_tag={pinned_tag}"
        )
    platforms = desktop.get("platforms")
    if not isinstance(platforms, dict):
        raise ValueError("desktop latest.json must define platforms")
    expected_prefix = f"{DOWNLOAD_BASE}/{pinned_tag}/"
    for platform in DESKTOP_UPDATER_PLATFORMS:
        entry = platforms.get(platform)
        if not isinstance(entry, dict):
            raise ValueError(f"desktop latest.json is missing platform {platform}")
        url = entry.get("url")
        if not isinstance(url, str) or not url.startswith(expected_prefix):
            raise ValueError(
                f"desktop latest.json platform {platform} url {url!r} does not target {expected_prefix}"
            )
    return desktop_tag, raw_version


DESKTOP_ACTIVATION_SOURCES = (
    "desktop/package.json",
    "desktop/src/App.tsx",
    "desktop/src/lib/tauri.ts",
    "desktop/src-tauri/src/lib.rs",
    "desktop/src-tauri/src/legacy_upgrade.rs",
    "desktop/src-tauri/src/commands.rs",
    "desktop/src-tauri/src/background_promotion.rs",
)


def check_desktop_activation_source(source_root: Path, expected_tag: str) -> dict:
    source: dict[str, str] = {}
    hashes: dict[str, str] = {}
    for relative in DESKTOP_ACTIVATION_SOURCES:
        path = source_root / relative
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"missing regular automatic-activation source: {relative}")
        with path.open("rb") as handle:
            raw = handle.read(MAX_METADATA_BYTES + 1)
        if len(raw) > MAX_METADATA_BYTES:
            raise ValueError(f"automatic-activation source exceeds size limit: {relative}")
        source[relative] = raw.decode("utf-8")
        hashes[relative] = hashlib.sha256(raw).hexdigest()
    version = json.loads(source["desktop/package.json"]).get("version")
    if not isinstance(version, str) or SEMVER_RE.fullmatch(version) is None:
        raise ValueError("desktop activation source has no strict package version")
    if f"v{version}" != expected_tag:
        raise ValueError("desktop activation source version differs from the pinned release")
    if tuple(map(int, version.split("."))) < (0, 8, 29):
        raise ValueError("automatic installed-worker activation requires desktop v0.8.29 or newer")
    app = source["desktop/src/App.tsx"]
    api = source["desktop/src/lib/tauri.ts"]
    startup = source["desktop/src-tauri/src/lib.rs"]
    legacy = source["desktop/src-tauri/src/legacy_upgrade.rs"]
    commands = source["desktop/src-tauri/src/commands.rs"]
    retry = source["desktop/src-tauri/src/background_promotion.rs"]
    forbidden = {
        "legacy compute modal": "LegacyUpgradeDialog" in app,
        "legacy compute question IPC": any(
            token in api or token in startup
            for token in ("load_legacy_compute_question", "answer_legacy_compute_question")
        ),
        "legacy startup opt-in hold": any(
            token in startup for token in ("hold_at_startup(", "hold_until_answered(")
        ),
        "permanent inactive recovery exit": "outcome.ends_loop()" in retry,
    }
    for name, present in forbidden.items():
        if present:
            raise ValueError(f"remove {name}; enrolled workers must activate without another opt-in")
    required = {
        "installed compute defaults": "apply_compute_default(" in startup or "apply_compute_default(" in legacy,
        "verified model startup promotion": "promote_consented_install_on_startup(" in startup,
        "bounded recovery reconciliation": "background_promotion::run_retry_loop(" in startup,
        "released legacy store regressions": "v07-desktop-stores.json" in legacy,
        "persisted compute choices": "compute_consent" in commands and "save_to(" in commands,
    }
    for name, present in required.items():
        if not present:
            raise ValueError(f"automatic activation is missing {name}; restore its implementation and regression coverage")
    return {
        "schema": "arc.desktop-automatic-activation-source.v1",
        "desktop_release": expected_tag,
        "automatic_activation": True,
        "evidence_scope": "source contract; native behavior requires separate release qualification",
        "source_sha256": hashes,
    }


def assemble_handoff(
    pins_path: Path,
    release_dir: Path,
    handoff_dir: Path,
    *,
    automatic_activation: bool,
    source_commit: str,
    workflow_run: str,
) -> dict:
    if type(automatic_activation) is not bool:
        raise ValueError("automatic_activation must be a boolean")
    if not isinstance(source_commit, str) or SHA40_RE.fullmatch(source_commit) is None:
        raise ValueError(f"source_commit must be 40 lowercase hex characters, got {source_commit!r}")
    if not isinstance(workflow_run, str) or not workflow_run.strip() or "\n" in workflow_run or "\r" in workflow_run:
        raise ValueError("workflow_run must be a non-empty single-line string")
    pins = load_handoff_pins(pins_path)
    node_release = pins["node_release"]
    pinned_tag = node_release["tag"]
    pinned_version = node_release["version"]
    privacy_safe = node_release["worker_names_privacy_safe"]
    if release_dir.is_symlink() or not release_dir.is_dir():
        raise ValueError(f"release_dir must be a real directory: {release_dir}")
    latest_path = release_dir / "latest.json"
    if latest_path.is_symlink() or not latest_path.is_file():
        raise ValueError(f"missing regular desktop manifest: {latest_path}")
    if latest_path.stat().st_size > MAX_METADATA_BYTES:
        raise ValueError(f"desktop manifest exceeds {MAX_METADATA_BYTES} bytes: {latest_path}")
    desktop = json.loads(latest_path.read_text(encoding="utf-8"))
    desktop_tag, desktop_version = validate_desktop_latest_manifest(desktop, pinned_tag, pinned_version)

    present_assets: dict[str, str] = {}
    for path in sorted(release_dir.iterdir()):
        if path.name == "SHA256SUMS":
            continue
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"release asset must be a regular file: {path}")
        if path.name not in HANDOFF_REQUIRED_ASSETS:
            raise ValueError(f"unexpected release asset in handoff directory: {path.name}")
        present_assets[path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
    if set(present_assets) != HANDOFF_REQUIRED_ASSETS:
        missing = sorted(HANDOFF_REQUIRED_ASSETS - set(present_assets))
        raise ValueError(f"handoff release directory is missing required assets: {missing}")

    blockers: list[str] = []
    if not privacy_safe:
        blockers.append(
            f"pinned arc-node {pinned_tag} publishes worker hostnames (needs a build with PR #134)"
        )
    if not automatic_activation:
        blockers.append(f"desktop release {desktop_tag} has not passed the automatic installed-worker activation contract")
    provenance = {
        "schema": "arc.legacy-bridge.handoff.v1",
        "bridge_tag": "v" + pins["bridge_version"],
        "source_commit": source_commit,
        "workflow_run": workflow_run,
        "pinned_node_release": pinned_tag,
        "pinned_node_commit": node_release["commit"],
        "desktop_release": desktop_tag,
        "assets": present_assets,
        "automatic_activation": automatic_activation,
        "eligible_for_latest": not blockers,
        "blockers": blockers,
    }
    notes = (
        f"ARC Node v{pins['bridge_version']}: bridge from v0.7 to the new network\n\n"
        "This release exists so installs made by ARC v0.7 can move to the\n"
        "current network without any manual steps. It is not a v0.7 feature\n"
        "release.\n\n"
        "- Headless v0.7 nodes: the daily v0.7 updater installs a small\n"
        "  launcher as `bin/arc-node`. It leaves the v0.7 data directory exactly\n"
        f"  as it is, downloads arc-node {pinned_version} pinned by\n"
        "  tag and SHA-256 after checking the owner-signed release manifest,\n"
        "  and runs it at stake 0 in a fresh data directory. Enrolled workers\n"
        "  prepare the verified model and activate compute automatically,\n"
        "  subject to available resources and recovery completion. The operator\n"
        "  can stop contribution with `--legacy-bridge-compute off`.\n"
        "- Desktop v0.7 apps: starting the node installs the same launcher.\n"
        f"  Settings > Check for updates installs ARC Node {desktop_version}, which\n"
        "  automatically resumes enrolled workers after recovery without another\n"
        "  compute question. Existing explicit off choices remain available in Settings.\n\n"
        "New installs should use the current v0.8 release and its installer,\n"
        "not this release.\n"
    )
    handoff_dir.mkdir(parents=True, exist_ok=True)
    (handoff_dir / "legacy-bridge-provenance.json").write_text(
        json.dumps(provenance, indent=2) + "\n", encoding="utf-8"
    )
    (handoff_dir / "RELEASE-NOTES.md").write_text(notes, encoding="utf-8")
    return provenance


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tag", help="exact v0.8 release tag (default: the tag in the current pins)")
    parser.add_argument("--bridge-version", help="bridge release version (default: keep the current one)")
    parser.add_argument("--pins", type=Path, default=PINS, help="path to legacy bridge pins JSON")
    parser.add_argument("--requested-desktop-tag", default="", help="explicit workflow_dispatch desktop_tag")
    parser.add_argument("--release-dir", type=Path, help="staged handoff release directory")
    parser.add_argument("--handoff-dir", type=Path, help="output directory for provenance and release notes")
    parser.add_argument("--automatic-activation", help="whether the verified desktop release passed the automatic activation contract")
    parser.add_argument("--desktop-source-root", type=Path, help="extracted source of the exact pinned desktop release")
    parser.add_argument("--source-commit", help="40-hex git commit SHA for handoff provenance")
    parser.add_argument("--workflow-run", help="run_id/run_attempt identifier for handoff provenance")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--write", action="store_true")
    mode.add_argument("--check", action="store_true")
    mode.add_argument("--resolve-desktop-tag", action="store_true")
    mode.add_argument("--assemble-handoff", action="store_true")
    mode.add_argument("--check-desktop-activation", action="store_true")
    args = parser.parse_args(argv)
    if args.check_desktop_activation:
        try:
            if args.desktop_source_root is None:
                raise ValueError("--check-desktop-activation requires --desktop-source-root")
            expected_tag = resolve_desktop_tag(args.pins, args.requested_desktop_tag)
            print(json.dumps(check_desktop_activation_source(args.desktop_source_root, expected_tag), indent=2))
        except (ValueError, OSError, UnicodeError, json.JSONDecodeError) as error:
            print(f"ERROR: {error}", file=sys.stderr)
            return 1
        return 0
    if args.resolve_desktop_tag:
        try:
            if args.tag or args.bridge_version:
                raise ValueError("--resolve-desktop-tag does not accept --tag or --bridge-version")
            print(resolve_desktop_tag(args.pins, args.requested_desktop_tag))
        except (ValueError, OSError, json.JSONDecodeError) as error:
            print(f"ERROR: {error}", file=sys.stderr)
            return 1
        return 0
    if args.assemble_handoff:
        try:
            if args.tag or args.bridge_version:
                raise ValueError("--assemble-handoff does not accept --tag or --bridge-version")
            if (
                args.release_dir is None
                or args.handoff_dir is None
                or args.automatic_activation is None
                or args.source_commit is None
                or args.workflow_run is None
            ):
                raise ValueError(
                    "--assemble-handoff requires --release-dir, --handoff-dir, --automatic-activation, --source-commit, and --workflow-run"
                )
            automatic_activation = parse_strict_bool_flag(args.automatic_activation, "--automatic-activation")
            provenance = assemble_handoff(
                args.pins,
                args.release_dir,
                args.handoff_dir,
                automatic_activation=automatic_activation,
                source_commit=args.source_commit,
                workflow_run=args.workflow_run,
            )
        except (ValueError, OSError, json.JSONDecodeError) as error:
            print(f"ERROR: {error}", file=sys.stderr)
            return 1
        print(json.dumps(provenance, indent=2))
        return 0
    previous = json.loads(args.pins.read_text(encoding="utf-8"))
    tag = args.tag or previous["node_release"]["tag"]
    subprocess.run(
        ["git", "-C", str(REPO_ROOT), "fetch", "--no-tags", "--depth=1", "origin", f"refs/tags/{tag}:refs/tags/{tag}"],
        stdin=subprocess.DEVNULL,
        check=False,
        capture_output=True,
        timeout=GIT_TIMEOUT_SECONDS,
        env=env_without_tokens(),
    )
    pins = build_pins(tag, args.bridge_version or previous["bridge_version"], previous)
    rendered = json.dumps(pins, indent=2) + "\n"
    if args.write:
        args.pins.write_text(rendered, encoding="utf-8")
        written_label = args.pins.relative_to(REPO_ROOT) if args.pins.is_relative_to(REPO_ROOT) else args.pins
        print(f"wrote {written_label} for {tag} (privacy-safe worker names: {pins['node_release']['worker_names_privacy_safe']})")
        return 0
    if json.loads(rendered) != previous:
        print("the committed pins differ from what the live release yields:", file=sys.stderr)
        for key in sorted(set(pins) | set(previous)):
            if pins.get(key) != previous.get(key):
                print(f"  {key}: committed {json.dumps(previous.get(key))[:200]} != derived {json.dumps(pins.get(key))[:200]}", file=sys.stderr)
        return 1
    print(f"committed pins match {tag}: signed manifest, GitHub digests, origins, model, shard worker, privacy flag")
    return 0


if __name__ == "__main__":
    sys.exit(main())
