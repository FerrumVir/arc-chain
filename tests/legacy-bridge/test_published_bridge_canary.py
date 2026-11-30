#!/usr/bin/env python3
from __future__ import annotations

import ast
import errno
import hashlib
import http.client
import importlib.util
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
import urllib.error
import urllib.request

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
SPEC = importlib.util.spec_from_file_location(
    "fetch_published_bridge_canary",
    HERE / "fetch_published_bridge_canary.py",
)
CANARY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CANARY)

SAMPLE_COMMIT = "a" * 40
SAMPLE_NODE_COMMIT = "b" * 40
SAMPLE_TAG = "v0.7.99"
SAMPLE_NODE_TAG = "v0.8.99"
SAMPLE_VERSION_LINE = "arc-node 0.7.99 (ARC legacy bridge; starts arc-node 0.8.99)"


class FakeStreamResponse:
    def __init__(self, chunks: list[bytes | Exception]) -> None:
        self._chunks = list(chunks)

    def read(self, _size: int = -1) -> bytes:
        if not self._chunks:
            return b""
        item = self._chunks.pop(0)
        if isinstance(item, Exception):
            raise item
        return item

    def __enter__(self) -> FakeStreamResponse:
        return self

    def __exit__(self, *_exc: object) -> bool:
        return False


def make_release_fixture(
    *,
    tag: str = SAMPLE_TAG,
    commit: str = SAMPLE_COMMIT,
    linux_payload: bytes = b"fake-static-linux-launcher-bytes",
    latest_json_payload: bytes = b'{"version":"0.8.99","platforms":{}}\n',
    author_login: str = "FerrumVir",
) -> tuple[dict[str, object], dict[str, bytes], str, str]:
    payloads: dict[str, bytes] = {
        "arc-node-linux-aarch64": b"aarch64-launcher",
        "arc-node-linux-x86_64": linux_payload,
        "arc-node-macos-arm64": b"macos-arm64-launcher",
        "arc-node-macos-x86_64": b"macos-x86_64-launcher",
        "arc-node-windows-x86_64.exe": b"windows-x86_64-launcher",
        "latest.json": latest_json_payload,
    }
    checksum_lines = [
        f"{hashlib.sha256(payloads[name]).hexdigest()}  {name}"
        for name in sorted(payloads)
    ]
    payloads["SHA256SUMS"] = ("\n".join(checksum_lines) + "\n").encode("utf-8")
    assets = []
    for index, name in enumerate(sorted(payloads), start=1001):
        raw = payloads[name]
        assets.append(
            {
                "id": index,
                "name": name,
                "size": len(raw),
                "state": "uploaded",
                "uploader": {"login": author_login},
                "digest": "sha256:" + hashlib.sha256(raw).hexdigest(),
                "browser_download_url": f"{CANARY.DOWNLOAD_BASE}/{tag}/{name}",
            }
        )
    release: dict[str, object] = {
        "id": 987654,
        "tag_name": tag,
        "name": tag,
        "draft": False,
        "prerelease": False,
        "immutable": True,
        "target_commitish": commit,
        "author": {"login": author_login},
        "assets": assets,
    }
    linux_sha = hashlib.sha256(linux_payload).hexdigest()
    latest_sha = hashlib.sha256(latest_json_payload).hexdigest()
    return release, payloads, linux_sha, latest_sha


def make_signed_node_manifest(
    *,
    node_tag: str = SAMPLE_NODE_TAG,
    node_commit: str = SAMPLE_NODE_COMMIT,
    latest_sha: str,
) -> tuple[bytes, bytes, dict[str, object]]:
    manifest = (
        "\n".join(
            [
                "# ARC release manifest v1",
                f"# repository={CANARY.REPOSITORY}",
                f"# tag={node_tag}",
                f"# commit={node_commit}",
                f"{'c' * 64}  arc-node-linux-x86_64",
                f"{latest_sha}  latest.json",
            ]
        )
        + "\n"
    ).encode("utf-8")
    signature = b"-----BEGIN SSH SIGNATURE-----\nfixture\n-----END SSH SIGNATURE-----\n"
    pins: dict[str, object] = {
        "schema": "arc.legacy-bridge.pins.v1",
        "bridge_version": SAMPLE_TAG.removeprefix("v"),
        "repository": CANARY.REPOSITORY,
        "node_release": {
            "tag": node_tag,
            "version": node_tag.removeprefix("v"),
            "commit": node_commit,
            "manifest": {
                "name": "SHA256SUMS",
                "sha256": hashlib.sha256(manifest).hexdigest(),
                "size": len(manifest),
            },
            "manifest_signature": {
                "name": "SHA256SUMS.sig",
                "sha256": hashlib.sha256(signature).hexdigest(),
                "size": len(signature),
            },
        },
    }
    return manifest, signature, pins


class PublishedCanaryInputAndMetadataTests(unittest.TestCase):
    def test_validate_tag_and_digest_rejects_partial_and_malformed_inputs(self):
        valid_sha = "0123456789abcdef" * 4
        self.assertEqual(
            CANARY.validate_tag_and_digest("v0.7.15", valid_sha),
            ("v0.7.15", valid_sha),
        )
        for bad_tag, bad_sha in (
            ("", valid_sha),
            ("v0.7.15", ""),
            ("  v0.7.15", valid_sha),
            ("v0.7.15\n", valid_sha),
            ("v0.8.28", valid_sha),
            ("v0.7.015", valid_sha),
            ("0.7.15", valid_sha),
            ("v0.7.15", valid_sha.upper()),
            ("v0.7.15", "0" * 63),
            ("v0.7.15", valid_sha + "\n"),
            ("v0.7.15", "g" * 64),
        ):
            with self.subTest(tag=bad_tag, sha=bad_sha):
                with self.assertRaises(ValueError):
                    CANARY.validate_tag_and_digest(bad_tag, bad_sha)

    def test_validate_published_bridge_release_accepts_exact_commit_or_main_and_rejects_violations(self):
        release, _, linux_sha, _ = make_release_fixture()
        latest = {"tag_name": "v0.7.14"}
        assets = CANARY.validate_published_bridge_release(
            release, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
        )
        self.assertEqual(set(assets), CANARY.EXPECTED_RELEASE_ASSETS)

        main_target = json.loads(json.dumps(release))
        main_target["target_commitish"] = "main"
        CANARY.validate_published_bridge_release(
            main_target, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
        )

        with self.assertRaisesRegex(ValueError, "already GitHub Latest"):
            CANARY.validate_published_bridge_release(
                release, {"tag_name": SAMPLE_TAG}, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        for field, bad_value in (
            ("id", True),
            ("id", 0),
            ("tag_name", "v0.7.14"),
            ("name", "ARC Chain " + SAMPLE_TAG),
            ("draft", True),
            ("prerelease", True),
            ("immutable", False),
            ("immutable", None),
            ("author", {"login": "other-user"}),
            ("target_commitish", "e" * 40),
            ("target_commitish", "feature-branch"),
        ):
            with self.subTest(field=field, bad_value=bad_value):
                mutated = json.loads(json.dumps(release))
                mutated[field] = bad_value
                with self.assertRaises(ValueError):
                    CANARY.validate_published_bridge_release(
                        mutated, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
                    )

        with self.assertRaisesRegex(ValueError, "missing required assets"):
            missing = json.loads(json.dumps(release))
            missing["assets"] = [a for a in missing["assets"] if a["name"] != "latest.json"]
            CANARY.validate_published_bridge_release(
                missing, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        with self.assertRaisesRegex(ValueError, "unexpected bridge release asset"):
            extra = json.loads(json.dumps(release))
            extra["assets"].append(dict(extra["assets"][0], id=9999, name="extra.bin"))
            CANARY.validate_published_bridge_release(
                extra, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        with self.assertRaisesRegex(ValueError, "duplicate release asset"):
            dup = json.loads(json.dumps(release))
            dup["assets"].append(dict(dup["assets"][0], id=9999))
            CANARY.validate_published_bridge_release(
                dup, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        with self.assertRaisesRegex(ValueError, "duplicate release asset id"):
            dup_id = json.loads(json.dumps(release))
            dup_id["assets"][1]["id"] = dup_id["assets"][0]["id"]
            CANARY.validate_published_bridge_release(
                dup_id, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        with self.assertRaisesRegex(ValueError, "exceeds bound"):
            oversized = json.loads(json.dumps(release))
            for item in oversized["assets"]:
                if item["name"] == CANARY.LINUX_ASSET:
                    item["size"] = CANARY.MAX_LAUNCHER_BYTES + 1
            CANARY.validate_published_bridge_release(
                oversized, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        with self.assertRaisesRegex(ValueError, "download URL differs"):
            bad_url = json.loads(json.dumps(release))
            bad_url["assets"][0]["browser_download_url"] = "https://example.invalid/asset"
            CANARY.validate_published_bridge_release(
                bad_url, latest, SAMPLE_TAG, SAMPLE_COMMIT, linux_sha
            )

        with self.assertRaisesRegex(ValueError, "differs from expected"):
            CANARY.validate_published_bridge_release(
                release, latest, SAMPLE_TAG, SAMPLE_COMMIT, "f" * 64
            )

    def test_parse_checksums_manifest_rejects_duplicates_missing_extra_traversal_and_crlf(self):
        _, payloads, _, latest_sha = make_release_fixture()
        parsed = CANARY.parse_checksums_manifest(
            payloads["SHA256SUMS"], CANARY.EXPECTED_MANIFEST_ENTRIES, exact_entries=True
        )
        self.assertEqual(set(parsed), CANARY.EXPECTED_MANIFEST_ENTRIES)
        self.assertEqual(parsed["latest.json"], latest_sha)

        lines = payloads["SHA256SUMS"].decode("utf-8").splitlines()
        with self.assertRaisesRegex(ValueError, "duplicate SHA256SUMS entry"):
            CANARY.parse_checksums_manifest(
                ("\n".join(lines + [lines[0]]) + "\n").encode("utf-8"),
                CANARY.EXPECTED_MANIFEST_ENTRIES,
                exact_entries=True,
            )
        with self.assertRaisesRegex(ValueError, "missing="):
            CANARY.parse_checksums_manifest(
                ("\n".join(lines[:-1]) + "\n").encode("utf-8"),
                CANARY.EXPECTED_MANIFEST_ENTRIES,
                exact_entries=True,
            )
        with self.assertRaisesRegex(ValueError, "extra="):
            CANARY.parse_checksums_manifest(
                ("\n".join(lines + [f"{'1' * 64}  extra-file"]) + "\n").encode("utf-8"),
                CANARY.EXPECTED_MANIFEST_ENTRIES,
                exact_entries=True,
            )
        with self.assertRaisesRegex(ValueError, "malformed SHA256SUMS record"):
            CANARY.parse_checksums_manifest(
                ("\n".join(lines[:-1] + [f"{'1' * 64}  ../latest.json"]) + "\n").encode("utf-8"),
                CANARY.EXPECTED_MANIFEST_ENTRIES,
                exact_entries=True,
            )
        with self.assertRaisesRegex(ValueError, "LF line endings"):
            CANARY.parse_checksums_manifest(
                payloads["SHA256SUMS"].replace(b"\n", b"\r\n"),
                CANARY.EXPECTED_MANIFEST_ENTRIES,
                exact_entries=True,
            )


class PublishedCanaryNetworkAndTokenBoundaryTests(unittest.TestCase):
    def test_api_token_restricted_to_api_github_with_no_redirects_and_bounded_read(self):
        with patch.dict(os.environ, {"GH_TOKEN": "fixture-canary-token"}, clear=True):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = io.BytesIO(b'{"id": 1}')
                url = f"{CANARY.API_BASE}/releases/tags/{SAMPLE_TAG}"
                self.assertEqual(CANARY.fetch_api_json(url, attempts=1), {"id": 1})
                request = build.return_value.open.call_args.args[0]
                self.assertEqual(request.full_url, url)
                self.assertEqual(request.get_header("Authorization"), "Bearer fixture-canary-token")
                self.assertIsInstance(build.call_args.args[0], CANARY.RejectMetadataRedirects)

        for bad_url in (
            "http://api.github.com/repos/FerrumVir/arc-chain/releases/tags/v0.7.15",
            "https://github.com/FerrumVir/arc-chain/releases/download/v0.7.15/SHA256SUMS",
            "https://api.github.com/repos/OtherOrg/arc-chain/releases/tags/v0.7.15",
        ):
            with self.subTest(url=bad_url):
                with self.assertRaises(ValueError):
                    CANARY.fetch_api_json(bad_url, attempts=1)

        with patch.object(urllib.request, "build_opener") as build:
            build.return_value.open.return_value = io.BytesIO(b" " * (CANARY.MAX_METADATA_BYTES + 1))
            with self.assertRaisesRegex(ValueError, "exceeds 4 MiB"):
                CANARY.fetch_api_json(f"{CANARY.API_BASE}/releases/tags/{SAMPLE_TAG}", attempts=1)

        for status in (302, 403):
            with self.subTest(status=status):
                url = f"{CANARY.API_BASE}/releases/tags/{SAMPLE_TAG}"
                with patch.object(urllib.request, "build_opener") as build:
                    build.return_value.open.side_effect = urllib.error.HTTPError(
                        url, status, "denied", {}, None
                    )
                    with self.assertRaises(urllib.error.HTTPError):
                        CANARY.fetch_api_json(url, attempts=3)
                    self.assertEqual(build.return_value.open.call_count, 1)

    def test_anonymous_download_never_sends_token_and_enforces_redirects_size_and_digest(self):
        payload = b"published-launcher-bytes"
        digest = hashlib.sha256(payload).hexdigest()
        url = f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_TAG}/{CANARY.LINUX_ASSET}"

        with patch.dict(
            os.environ,
            {"GH_TOKEN": "must-never-be-sent", "GITHUB_TOKEN": "also-never-sent"},
            clear=True,
        ):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = FakeStreamResponse([payload[:10], payload[10:]])
                result = CANARY.download_anonymous_asset(url, len(payload), digest, 1024, attempts=1)
                self.assertEqual(result, payload)
                request = build.return_value.open.call_args.args[0]
                self.assertIsNone(request.get_header("Authorization"))
                self.assertIsInstance(build.call_args.args[0], CANARY.SafeAssetRedirectHandler)

            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = FakeStreamResponse([payload, b"extra"])
                with self.assertRaisesRegex(ValueError, "exceeded size bound"):
                    CANARY.download_anonymous_asset(url, len(payload), digest, 1024, attempts=1)

            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = FakeStreamResponse([b"x" * len(payload)])
                with self.assertRaisesRegex(ValueError, "digest"):
                    CANARY.download_anonymous_asset(url, len(payload), digest, 1024, attempts=1)

            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.side_effect = urllib.error.HTTPError(
                    url, 404, "not found", {}, None
                )
                with self.assertRaises(urllib.error.HTTPError):
                    CANARY.download_anonymous_asset(url, len(payload), digest, 1024, attempts=3)
                self.assertEqual(build.return_value.open.call_count, 1)

        handler = CANARY.SafeAssetRedirectHandler(max_redirects=2)
        orig = urllib.request.Request(
            url,
            headers={"Authorization": "Bearer leak", "Cookie": "sid=leak", "User-Agent": "ua"},
        )
        redirected = handler.redirect_request(
            orig,
            None,
            302,
            "Found",
            {},
            "https://release-assets.githubusercontent.com/github-production-release-asset/123",
        )
        self.assertIsNotNone(redirected)
        self.assertIsNone(redirected.get_header("Authorization"))
        self.assertIsNone(redirected.get_header("Cookie"))
        canonical_redirect = handler.redirect_request(
            orig,
            None,
            302,
            "Found",
            {},
            f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_TAG}/{CANARY.LINUX_ASSET}",
        )
        self.assertIsNotNone(canonical_redirect)
        self.assertIsNone(canonical_redirect.get_header("Authorization"))
        for bad_target in (
            "http://objects.githubusercontent.com/asset",
            "https://evil.example/asset",
            "https://github.com/OtherOrg/arc-chain/releases/download/v0.7.99/arc-node-linux-x86_64",
            "https://github.com/FerrumVir/arc-chain/archive/main.tar.gz",
            "https://user:pass@objects.githubusercontent.com/asset",
            "https://objects.githubusercontent.com:8443/asset",
            "https://objects.githubusercontent.com:bad/asset",
            "https://\uff41\uff42\uff43.githubusercontent.com/asset",
            "https://.githubusercontent.com/asset",
            "/relative/path",
        ):
            with self.subTest(target=bad_target):
                strict_handler = CANARY.SafeAssetRedirectHandler()
                self.assertIsNone(strict_handler.redirect_request(orig, None, 302, "Found", {}, bad_target))

        capped = CANARY.SafeAssetRedirectHandler(max_redirects=1)
        self.assertIsNotNone(
            capped.redirect_request(orig, None, 302, "Found", {}, "https://objects.githubusercontent.com/a")
        )
        self.assertIsNone(
            capped.redirect_request(orig, None, 302, "Found", {}, "https://objects.githubusercontent.com/b")
        )

    def test_interrupted_http_reads_retry_and_report_redacted_error(self):
        api_url = f"{CANARY.API_BASE}/releases/tags/{SAMPLE_TAG}"
        with patch.object(CANARY.time, "sleep", return_value=None):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.side_effect = [
                    FakeStreamResponse([http.client.IncompleteRead(b'{"id":', 10)]),
                    FakeStreamResponse([ConnectionResetError("peer reset")]),
                    io.BytesIO(b'{"id": 7}'),
                ]
                self.assertEqual(CANARY.fetch_api_json(api_url, attempts=3), {"id": 7})
                self.assertEqual(build.return_value.open.call_count, 3)

            with patch.object(
                CANARY,
                "fetch_latest_release_metadata",
                side_effect=[http.client.IncompleteRead(b"{", 5), {"tag_name": "v0.7.14"}],
            ) as latest_mock:
                self.assertEqual(CANARY.fetch_latest_release_with_retries(attempts=3), {"tag_name": "v0.7.14"})
                self.assertEqual(latest_mock.call_count, 2)

            payload = b"complete-published-launcher"
            digest = hashlib.sha256(payload).hexdigest()
            asset_url = f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_TAG}/{CANARY.LINUX_ASSET}"
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.side_effect = [
                    FakeStreamResponse([payload[:8], http.client.IncompleteRead(payload[:8], len(payload) - 8)]),
                    FakeStreamResponse([TimeoutError("socket read timed out")]),
                    FakeStreamResponse([payload[:8], payload[8:]]),
                ]
                result = CANARY.download_anonymous_asset(asset_url, len(payload), digest, 1024, attempts=3)
                self.assertEqual(result, payload)
                self.assertEqual(build.return_value.open.call_count, 3)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            error_out = root / "evidence" / "fetch-error.json"
            argv = [
                "fetch_published_bridge_canary.py",
                "--repo",
                str(root),
                "--pins",
                str(root / "active.json"),
                "--tag",
                SAMPLE_TAG,
                "--expected-linux-sha256",
                "0" * 64,
                "--out-binary",
                str(root / "published" / "arc-node-linux-x86_64"),
                "--receipt",
                str(root / "evidence" / "published-asset.json"),
                "--error-out",
                str(error_out),
            ]
            with patch.dict(os.environ, {"GH_TOKEN": "secret-incomplete-token"}, clear=False):
                with patch.object(CANARY.sys, "argv", argv):
                    with patch.object(
                        CANARY,
                        "prepare_published_canary",
                        side_effect=http.client.IncompleteRead(b"partial", 42),
                    ):
                        stderr_buffer = io.StringIO()
                        with patch.object(CANARY.sys, "stderr", stderr_buffer):
                            code = CANARY.main()
            self.assertEqual(code, 1)
            err_doc = json.loads(error_out.read_text(encoding="utf-8"))
            self.assertEqual(err_doc["status"], "error")
            self.assertIn("IncompleteRead", err_doc["error"])

            redacted_error_out = root / "evidence" / "fetch-error-http.json"
            argv_redacted = [*argv[:-1], str(redacted_error_out)]
            with patch.dict(os.environ, {"GH_TOKEN": "secret-http-token"}, clear=False):
                with patch.object(CANARY.sys, "argv", argv_redacted):
                    with patch.object(
                        CANARY,
                        "prepare_published_canary",
                        side_effect=http.client.BadStatusLine("secret-http-token"),
                    ):
                        stderr_buffer = io.StringIO()
                        with patch.object(CANARY.sys, "stderr", stderr_buffer):
                            code = CANARY.main()
            self.assertEqual(code, 1)
            self.assertNotIn("secret-http-token", stderr_buffer.getvalue())
            redacted_doc = json.loads(redacted_error_out.read_text(encoding="utf-8"))
            self.assertEqual(redacted_doc["status"], "error")
            self.assertIn("BadStatusLine", redacted_doc["error"])
            self.assertNotIn("secret-http-token", redacted_doc["error"])
            self.assertIn("<redacted>", redacted_doc["error"])


class PublishedCanaryFilesystemAndFlowTests(unittest.TestCase):
    def test_write_regular_file_exclusive_rejects_traversal_existing_and_symlinks(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            with self.assertRaisesRegex(ValueError, "parent traversal"):
                CANARY.write_regular_file_exclusive(root / ".." / "escape", b"x", 0o600, "out")

            existing = root / "already.bin"
            existing.write_bytes(b"old")
            with self.assertRaisesRegex(ValueError, "already exists"):
                CANARY.write_regular_file_exclusive(existing, b"new", 0o600, "out")

            if hasattr(os, "symlink"):
                real_dir = root / "real"
                real_dir.mkdir()
                link_dir = root / "link"
                os.symlink(real_dir, link_dir)
                with self.assertRaisesRegex(ValueError, "symlinked directory"):
                    CANARY.write_regular_file_exclusive(link_dir / "file.bin", b"new", 0o600, "out")
                dangling = root / "dangling"
                os.symlink(root / "missing", dangling)
                with self.assertRaisesRegex(ValueError, "symlink"):
                    CANARY.write_regular_file_exclusive(dangling, b"new", 0o600, "out")

    def test_verify_downloaded_launcher_strips_tokens_and_rejects_dynamic_or_wrong_version(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            binary = root / "arc-node-linux-x86_64"
            binary.write_bytes(b"binary")
            seen_envs: list[dict[str, str]] = []
            seen_cmds: list[list[str]] = []
            seen_limits: list[tuple[float, int, int]] = []

            def fake_bounded(cmd, *, timeout, env, max_stdout_bytes, max_stderr_bytes, label):
                seen_cmds.append(list(cmd))
                seen_envs.append(dict(env))
                seen_limits.append((timeout, max_stdout_bytes, max_stderr_bytes))
                if cmd[0] == "file":
                    return (
                        0,
                        b"arc-node-linux-x86_64: ELF 64-bit LSB executable, statically linked\n",
                        b"",
                    )
                return 0, (SAMPLE_VERSION_LINE + "\n").encode("utf-8"), b""

            with patch.dict(os.environ, {"GH_TOKEN": "secret-tok", "GITHUB_TOKEN": "secret-tok2"}, clear=False):
                with patch.object(CANARY, "run_bounded_command", side_effect=fake_bounded):
                    file_out, version_out = CANARY.verify_downloaded_launcher(binary, "0.7.99", "0.8.99")
            self.assertIn("statically linked", file_out)
            self.assertEqual(version_out, SAMPLE_VERSION_LINE)
            self.assertEqual(seen_cmds[0], ["file", "--", str(binary.resolve())])
            self.assertEqual(seen_cmds[1], [str(binary.resolve()), "--version"])
            self.assertEqual(
                seen_limits,
                [
                    (30, CANARY.MAX_PROBE_OUTPUT_BYTES, CANARY.MAX_PROBE_OUTPUT_BYTES),
                    (30, CANARY.MAX_PROBE_OUTPUT_BYTES, CANARY.MAX_PROBE_OUTPUT_BYTES),
                ],
            )
            self.assertEqual(len(seen_envs), 2)
            for env in seen_envs:
                self.assertNotIn("GH_TOKEN", env)
                self.assertNotIn("GITHUB_TOKEN", env)

            def dynamic_run(cmd, **_kwargs):
                return 0, b"ELF 64-bit dynamically linked\n", b""

            with patch.object(CANARY, "run_bounded_command", side_effect=dynamic_run):
                with self.assertRaisesRegex(ValueError, "statically linked"):
                    CANARY.verify_downloaded_launcher(binary, "0.7.99", "0.8.99")

            for bad_version in (
                b"arc-node 0.7.14 (ARC legacy bridge; starts arc-node 0.8.99)\n",
                b"arc-node 0.7.99 (ARC legacy bridge; starts arc-node 0.8.27)\n",
                b"arc-node 0.7.99 (legacy bridge)\n",
                (SAMPLE_VERSION_LINE + " trailing\n").encode("utf-8"),
                (SAMPLE_VERSION_LINE + "\nextra-line\n").encode("utf-8"),
            ):
                with self.subTest(version=bad_version):
                    def bad_version_run(cmd, **_kwargs):
                        if cmd[0] == "file":
                            return 0, b"ELF 64-bit static-pie linked\n", b""
                        return 0, bad_version, b""

                    with patch.object(CANARY, "run_bounded_command", side_effect=bad_version_run):
                        with self.assertRaisesRegex(ValueError, "differs from expected"):
                            CANARY.verify_downloaded_launcher(binary, "0.7.99", "0.8.99")

    def test_run_bounded_command_enforces_live_stdout_stderr_caps_timeout_and_devnull(self):
        base_env = CANARY.sanitized_env(keep_tokens=False)

        rc, out, err = CANARY.run_bounded_command(
            [sys.executable, "-c", "import sys; data = sys.stdin.read(); sys.stdout.write(f'eof:{len(data)}')"],
            timeout=5,
            env=base_env,
            max_stdout_bytes=1024,
            max_stderr_bytes=1024,
            label="stdin-check",
        )
        self.assertEqual((rc, out, err), (0, b"eof:0", b""))

        stdout_spam = (
            "import sys, time\n"
            "chunk = b'a' * 8192\n"
            "while True:\n"
            "    try:\n"
            "        sys.stdout.buffer.write(chunk)\n"
            "        sys.stdout.buffer.flush()\n"
            "    except BrokenPipeError:\n"
            "        time.sleep(10)\n"
        )
        started = time.monotonic()
        with self.assertRaisesRegex(ValueError, "stdout-spam stdout exceeded 4096 bytes"):
            CANARY.run_bounded_command(
                [sys.executable, "-c", stdout_spam],
                timeout=10,
                env=base_env,
                max_stdout_bytes=4096,
                max_stderr_bytes=4096,
                label="stdout-spam",
            )
        self.assertLess(time.monotonic() - started, 5.0)

        stderr_spam = (
            "import sys, time\n"
            "chunk = b'e' * 8192\n"
            "while True:\n"
            "    try:\n"
            "        sys.stderr.buffer.write(chunk)\n"
            "        sys.stderr.buffer.flush()\n"
            "    except BrokenPipeError:\n"
            "        time.sleep(10)\n"
        )
        started = time.monotonic()
        with self.assertRaisesRegex(ValueError, "stderr-spam stderr exceeded 4096 bytes"):
            CANARY.run_bounded_command(
                [sys.executable, "-c", stderr_spam],
                timeout=10,
                env=base_env,
                max_stdout_bytes=4096,
                max_stderr_bytes=4096,
                label="stderr-spam",
            )
        self.assertLess(time.monotonic() - started, 5.0)

        started = time.monotonic()
        with self.assertRaises(subprocess.TimeoutExpired):
            CANARY.run_bounded_command(
                [sys.executable, "-c", "import time; time.sleep(30)"],
                timeout=0.3,
                env=base_env,
                max_stdout_bytes=4096,
                max_stderr_bytes=4096,
                label="hang-check",
            )
        self.assertLess(time.monotonic() - started, 5.0)

        rc, exact_out, exact_err = CANARY.run_bounded_command(
            [sys.executable, "-c", "import sys; sys.stdout.buffer.write(b'x' * 4096); sys.stderr.buffer.write(b'y' * 4096)"],
            timeout=5,
            env=base_env,
            max_stdout_bytes=4096,
            max_stderr_bytes=4096,
            label="exact-cap",
        )
        self.assertEqual((rc, exact_out, exact_err), (0, b"x" * 4096, b"y" * 4096))

        with self.assertRaisesRegex(ValueError, "stdout-cap-plus-1 stdout exceeded 4096 bytes"):
            CANARY.run_bounded_command(
                [sys.executable, "-c", "import sys; sys.stdout.buffer.write(b'x' * 4097)"],
                timeout=5,
                env=base_env,
                max_stdout_bytes=4096,
                max_stderr_bytes=4096,
                label="stdout-cap-plus-1",
            )

        with self.assertRaisesRegex(ValueError, "stderr-cap-plus-1 stderr exceeded 4096 bytes"):
            CANARY.run_bounded_command(
                [sys.executable, "-c", "import sys; sys.stderr.buffer.write(b'y' * 4097)"],
                timeout=5,
                env=base_env,
                max_stdout_bytes=4096,
                max_stderr_bytes=4096,
                label="stderr-cap-plus-1",
            )

        with patch.object(CANARY, "read_pipe_chunk", side_effect=OSError(errno.EIO, "injected pipe read error")):
            with self.assertRaisesRegex(OSError, "injected pipe read error"):
                CANARY.run_bounded_command(
                    [sys.executable, "-c", "import sys; sys.stdout.write('hello')"],
                    timeout=5,
                    env=base_env,
                    max_stdout_bytes=4096,
                    max_stderr_bytes=4096,
                    label="read-error",
                )

        real_killpg = os.killpg

        def failing_killpg(pgid: int, sig: int) -> None:
            try:
                real_killpg(pgid, sig)
            except ProcessLookupError:
                pass
            raise PermissionError(errno.EPERM, "simulated killpg failure")

        with patch.object(CANARY.os, "killpg", side_effect=failing_killpg):
            with self.assertRaisesRegex(OSError, "cleanup failed.*simulated killpg failure"):
                CANARY.run_bounded_command(
                    [sys.executable, "-c", "import time; time.sleep(30)"],
                    timeout=0.15,
                    env=base_env,
                    max_stdout_bytes=4096,
                    max_stderr_bytes=4096,
                    label="cleanup-error",
                )

        with patch.object(CANARY.os, "name", "nt"):
            with patch.object(CANARY.subprocess, "Popen", side_effect=AssertionError("must not spawn")):
                with self.assertRaisesRegex(OSError, "POSIX"):
                    CANARY.run_bounded_command(
                        [sys.executable, "-c", "pass"],
                        timeout=5,
                        env=base_env,
                        max_stdout_bytes=4096,
                        max_stderr_bytes=4096,
                        label="non-posix",
                    )

    def test_run_bounded_command_kills_descendant_holding_pipe_after_parent_exits(self):
        base_env = CANARY.sanitized_env(keep_tokens=False)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pid_file = root / "descendant.pid"
            pid_tmp = root / "descendant.pid.tmp"
            parent_code = (
                "import os, pathlib, subprocess, sys\n"
                "child = subprocess.Popen("
                "[sys.executable, '-c', 'import time; time.sleep(60)'], "
                "stdin=subprocess.DEVNULL, stdout=sys.stdout, stderr=sys.stderr)\n"
                f"tmp = pathlib.Path({str(pid_tmp)!r})\n"
                f"dst = pathlib.Path({str(pid_file)!r})\n"
                "tmp.write_text(str(child.pid), encoding='utf-8')\n"
                "os.replace(tmp, dst)\n"
                "os._exit(0)\n"
            )
            started = time.monotonic()
            with self.assertRaises(subprocess.TimeoutExpired):
                CANARY.run_bounded_command(
                    [sys.executable, "-c", parent_code],
                    timeout=1.0,
                    env=base_env,
                    max_stdout_bytes=4096,
                    max_stderr_bytes=4096,
                    label="descendant-pipe-hold",
                )
            elapsed = time.monotonic() - started
            self.assertLess(elapsed, 5.0)
            self.assertTrue(pid_file.is_file(), "parent did not record descendant pid before timeout")
            descendant_pid = int(pid_file.read_text(encoding="utf-8").strip())
            reap_deadline = time.monotonic() + 2.0
            dead = False
            while time.monotonic() < reap_deadline:
                try:
                    os.kill(descendant_pid, 0)
                except ProcessLookupError:
                    dead = True
                    break
                time.sleep(0.02)
            if not dead:
                try:
                    os.kill(descendant_pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                self.fail(f"descendant pid {descendant_pid} survived bounded command timeout")

    def test_run_pin_release_check_uses_bounded_command_and_propagates_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            script = root / "scripts" / "legacy-bridge" / "pin-release.py"
            script.parent.mkdir(parents=True)
            script.write_text("#!/usr/bin/env python3\n", encoding="utf-8")
            captured: list[dict[str, object]] = []

            def fake_ok(cmd, **kwargs):
                captured.append({"cmd": list(cmd), **kwargs})
                return 0, b"ok\n", b""

            with patch.dict(os.environ, {"GH_TOKEN": "api-only-token"}, clear=False):
                with patch.object(CANARY, "run_bounded_command", side_effect=fake_ok):
                    CANARY.run_pin_release_check(root)
            self.assertEqual(len(captured), 1)
            self.assertEqual(captured[0]["cmd"], [sys.executable, str(script), "--check"])
            self.assertEqual(captured[0]["timeout"], 120)
            self.assertEqual(captured[0]["max_stdout_bytes"], CANARY.MAX_SUBPROCESS_OUTPUT_BYTES)
            self.assertEqual(captured[0]["max_stderr_bytes"], CANARY.MAX_SUBPROCESS_OUTPUT_BYTES)
            self.assertEqual(captured[0]["env"]["GH_TOKEN"], "api-only-token")

            with patch.object(CANARY, "run_bounded_command", return_value=(1, b"", b"pins differ\n")):
                with self.assertRaisesRegex(ValueError, "pin-release.py --check failed: pins differ"):
                    CANARY.run_pin_release_check(root)

            if hasattr(os, "symlink"):
                link_root = root / "link-repo"
                link_script = link_root / "scripts" / "legacy-bridge" / "pin-release.py"
                link_script.parent.mkdir(parents=True)
                os.symlink(script, link_script)
                with self.assertRaisesRegex(ValueError, "missing or symlinked"):
                    CANARY.run_pin_release_check(link_root)

    def test_no_broad_exception_catches_in_canary_and_pin_release(self):
        for rel_path in (
            "tests/legacy-bridge/fetch_published_bridge_canary.py",
            "scripts/legacy-bridge/pin-release.py",
        ):
            source = (REPO_ROOT / rel_path).read_text(encoding="utf-8")
            tree = ast.parse(source, filename=rel_path)
            for node in ast.walk(tree):
                if isinstance(node, ast.ExceptHandler):
                    self.assertIsNotNone(node.type, f"bare except in {rel_path}:{node.lineno}")
                    names: list[str] = []
                    elements = node.type.elts if isinstance(node.type, ast.Tuple) else [node.type]
                    for elt in elements:
                        if isinstance(elt, ast.Name):
                            names.append(elt.id)
                        elif isinstance(elt, ast.Attribute):
                            names.append(elt.attr)
                    for forbidden in ("BaseException", "Exception"):
                        self.assertNotIn(
                            forbidden,
                            names,
                            f"broad except {forbidden} in {rel_path}:{node.lineno}",
                        )

    def test_prepare_published_canary_end_to_end_and_failure_diagnostics(self):
        release, payloads, linux_sha, latest_sha = make_release_fixture()
        node_manifest, node_sig, pins = make_signed_node_manifest(latest_sha=latest_sha)
        latest_meta = {"tag_name": "v0.7.14"}

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pins_path = root / "active.json"
            pins_path.write_text(json.dumps(pins, indent=2) + "\n", encoding="utf-8")
            out_binary = root / "published" / "arc-node-linux-x86_64"
            receipt_path = root / "evidence" / "published-asset.json"
            token_present_during_downloads: list[bool] = []
            verified_manifest_calls: list[tuple[bytes, bytes, str]] = []

            class FakeVerifier:
                def release_key(self) -> str:
                    return "ssh-ed25519 AAAAfixture"

                def verify_manifest(self, manifest: bytes, signature: bytes, key: str) -> None:
                    verified_manifest_calls.append((manifest, signature, key))

            def fake_download(url: str, expected_size: int, expected_sha256: str, max_bytes: int, attempts: int = 3) -> bytes:
                token_present_during_downloads.append(
                    "GH_TOKEN" in os.environ or "GITHUB_TOKEN" in os.environ
                )
                mapping = {
                    f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_NODE_TAG}/SHA256SUMS": node_manifest,
                    f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_NODE_TAG}/SHA256SUMS.sig": node_sig,
                    f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_TAG}/SHA256SUMS": payloads["SHA256SUMS"],
                    f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_TAG}/latest.json": payloads["latest.json"],
                    f"{CANARY.DOWNLOAD_BASE}/{SAMPLE_TAG}/{CANARY.LINUX_ASSET}": payloads[CANARY.LINUX_ASSET],
                }
                raw = mapping[url]
                self.assertEqual(len(raw), expected_size)
                self.assertEqual(hashlib.sha256(raw).hexdigest(), expected_sha256)
                self.assertLessEqual(expected_size, max_bytes)
                return raw

            with patch.dict(os.environ, {"GH_TOKEN": "ephemeral-secret", "GITHUB_TOKEN": "ephemeral-secret-2"}, clear=False):
                with patch.object(CANARY, "verify_checkout_and_tag", return_value=(SAMPLE_COMMIT, SAMPLE_COMMIT)):
                    with patch.object(CANARY, "run_pin_release_check", return_value=None) as pin_check:
                        with patch.object(CANARY, "fetch_api_json", return_value=release):
                            with patch.object(CANARY, "fetch_latest_release_metadata", return_value=latest_meta):
                                with patch.object(CANARY, "load_pin_release_module", return_value=FakeVerifier()):
                                    with patch.object(CANARY, "download_anonymous_asset", side_effect=fake_download):
                                        with patch.object(
                                            CANARY,
                                            "verify_downloaded_launcher",
                                            return_value=("ELF 64-bit statically linked", SAMPLE_VERSION_LINE),
                                        ) as verify_mock:
                                            receipt = CANARY.prepare_published_canary(
                                                repo_root=root,
                                                pins_path=pins_path,
                                                tag=SAMPLE_TAG,
                                                expected_linux_sha256=linux_sha,
                                                out_binary=out_binary,
                                                receipt_path=receipt_path,
                                            )
                self.assertNotIn("GH_TOKEN", os.environ)
                self.assertNotIn("GITHUB_TOKEN", os.environ)

            self.assertEqual(pin_check.call_count, 1)
            verify_mock.assert_called_once_with(out_binary, "0.7.99", "0.8.99")
            self.assertEqual(token_present_during_downloads, [False, False, False, False, False])
            self.assertEqual(len(verified_manifest_calls), 1)
            self.assertEqual(out_binary.read_bytes(), payloads[CANARY.LINUX_ASSET])
            saved = json.loads(receipt_path.read_text(encoding="utf-8"))
            self.assertEqual(saved, receipt)
            self.assertIs(saved["source_build_used"], False)
            self.assertEqual(saved["bridge_tag"], SAMPLE_TAG)
            self.assertEqual(saved["release_id"], 987654)
            self.assertEqual(saved["head_commit"], SAMPLE_COMMIT)
            self.assertEqual(saved["tag_commit"], SAMPLE_COMMIT)
            self.assertEqual(saved["latest_tag_before"], "v0.7.14")
            self.assertEqual(saved["linux_asset"]["sha256"], linux_sha)
            self.assertIs(saved["latest_json_asset"]["matches_signed_node_manifest"], True)

            bad_binary = root / "published-bad" / "arc-node-linux-x86_64"
            bad_receipt = root / "evidence-bad" / "published-asset.json"
            with patch.object(CANARY, "verify_checkout_and_tag", return_value=(SAMPLE_COMMIT, SAMPLE_COMMIT)):
                with patch.object(CANARY, "run_pin_release_check", return_value=None):
                    with patch.object(CANARY, "fetch_api_json", return_value=release):
                        with patch.object(CANARY, "fetch_latest_release_metadata", return_value=latest_meta):
                            with patch.object(CANARY, "fetch_signed_node_latest_sha256", return_value="d" * 64):
                                with self.assertRaisesRegex(ValueError, "signed node release digest"):
                                    CANARY.prepare_published_canary(
                                        repo_root=root,
                                        pins_path=pins_path,
                                        tag=SAMPLE_TAG,
                                        expected_linux_sha256=linux_sha,
                                        out_binary=bad_binary,
                                        receipt_path=bad_receipt,
                                    )
            self.assertFalse(bad_binary.exists())
            self.assertFalse(bad_receipt.exists())

            probe_fail_bin = root / "published-probe" / "arc-node-linux-x86_64"
            probe_fail_receipt = root / "evidence-probe" / "published-asset.json"
            with patch.object(CANARY, "verify_checkout_and_tag", return_value=(SAMPLE_COMMIT, SAMPLE_COMMIT)):
                with patch.object(CANARY, "run_pin_release_check", return_value=None):
                    with patch.object(CANARY, "fetch_api_json", return_value=release):
                        with patch.object(CANARY, "fetch_latest_release_metadata", return_value=latest_meta):
                            with patch.object(CANARY, "load_pin_release_module", return_value=FakeVerifier()):
                                with patch.object(CANARY, "download_anonymous_asset", side_effect=fake_download):
                                    with patch.object(
                                        CANARY,
                                        "verify_downloaded_launcher",
                                        side_effect=ValueError("wrong version output"),
                                    ):
                                        with self.assertRaisesRegex(ValueError, "wrong version output"):
                                            CANARY.prepare_published_canary(
                                                repo_root=root,
                                                pins_path=pins_path,
                                                tag=SAMPLE_TAG,
                                                expected_linux_sha256=linux_sha,
                                                out_binary=probe_fail_bin,
                                                receipt_path=probe_fail_receipt,
                                            )
            self.assertFalse(probe_fail_bin.exists())
            self.assertFalse(probe_fail_receipt.exists())

            error_out = root / "evidence-err" / "fetch-error.json"
            argv = [
                "fetch_published_bridge_canary.py",
                "--repo",
                str(root),
                "--pins",
                str(pins_path),
                "--tag",
                SAMPLE_TAG,
                "--expected-linux-sha256",
                linux_sha,
                "--out-binary",
                str(root / "err-bin" / "arc-node-linux-x86_64"),
                "--receipt",
                str(root / "evidence-err" / "published-asset.json"),
                "--error-out",
                str(error_out),
            ]
            with patch.dict(os.environ, {"GH_TOKEN": "top-secret-token-value"}, clear=False):
                with patch.object(CANARY.sys, "argv", argv):
                    with patch.object(
                        CANARY,
                        "prepare_published_canary",
                        side_effect=SystemExit("signature check failed with top-secret-token-value"),
                    ):
                        stderr_buffer = io.StringIO()
                        with patch.object(CANARY.sys, "stderr", stderr_buffer):
                            code = CANARY.main()
            self.assertEqual(code, 1)
            self.assertNotIn("top-secret-token-value", stderr_buffer.getvalue())
            err_doc = json.loads(error_out.read_text(encoding="utf-8"))
            self.assertEqual(err_doc["status"], "error")
            self.assertIs(err_doc["source_build_used"], False)
            self.assertNotIn("top-secret-token-value", err_doc["error"])
            self.assertIn("<redacted>", err_doc["error"])

    def test_checkout_tag_mismatch_pin_mismatch_macos_and_signed_manifest_failures(self):
        release, payloads, linux_sha, latest_sha = make_release_fixture()
        node_manifest, node_sig, pins = make_signed_node_manifest(latest_sha=latest_sha)

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pins_path = root / "active.json"
            pins_path.write_text(json.dumps(pins, indent=2) + "\n", encoding="utf-8")

            with self.assertRaisesRegex(ValueError, "macos=true"):
                CANARY.prepare_published_canary(
                    repo_root=root,
                    pins_path=pins_path,
                    tag=SAMPLE_TAG,
                    expected_linux_sha256=linux_sha,
                    out_binary=root / "b1",
                    receipt_path=root / "r1",
                    disallow_macos=True,
                )

            with self.assertRaisesRegex(ValueError, "does not match checked-in pins"):
                CANARY.prepare_published_canary(
                    repo_root=root,
                    pins_path=pins_path,
                    tag="v0.7.98",
                    expected_linux_sha256=linux_sha,
                    out_binary=root / "b2",
                    receipt_path=root / "r2",
                )

            seen_git_envs: list[dict[str, str]] = []
            seen_git_cmds: list[list[str]] = []

            def fake_git_mismatch(cmd, **kwargs):
                seen_git_cmds.append(list(cmd))
                seen_git_envs.append(dict(kwargs["env"]))
                if "HEAD" in cmd:
                    return 0, (SAMPLE_COMMIT + "\n").encode("utf-8"), b""
                if "fetch" in cmd:
                    return 0, b"", b""
                return 0, (("9" * 40) + "\n").encode("utf-8"), b""

            with patch.dict(os.environ, {"GH_TOKEN": "no-git-token", "GITHUB_TOKEN": "no-git-token-2"}, clear=False):
                with patch.object(CANARY, "run_bounded_command", side_effect=fake_git_mismatch):
                    with self.assertRaisesRegex(ValueError, "does not match published tag"):
                        CANARY.verify_checkout_and_tag(root, SAMPLE_TAG)
            self.assertEqual(len(seen_git_envs), 3)
            self.assertIn(CANARY.CANONICAL_GIT_URL, seen_git_cmds[1])
            self.assertNotIn("origin", seen_git_cmds[1])
            for env in seen_git_envs:
                self.assertNotIn("GH_TOKEN", env)
                self.assertNotIn("GITHUB_TOKEN", env)

            bad_pins = json.loads(json.dumps(pins))
            bad_pins["node_release"]["version"] = "0.8.27"
            bad_pins_path = root / "bad-version-active.json"
            bad_pins_path.write_text(json.dumps(bad_pins, indent=2) + "\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "node_release.version"):
                CANARY.load_pins(bad_pins_path)

            class FailingVerifier:
                def release_key(self) -> str:
                    return "ssh-ed25519 AAAAfixture"

                def verify_manifest(self, _manifest: bytes, _signature: bytes, _key: str) -> None:
                    raise SystemExit("SHA256SUMS.sig does not verify")

            with patch.object(CANARY, "download_anonymous_asset", side_effect=[node_manifest, node_sig]):
                with self.assertRaises(SystemExit):
                    CANARY.fetch_signed_node_latest_sha256(root, pins, pin_release_module=FailingVerifier())

            bad_checksums = payloads["SHA256SUMS"].replace(linux_sha.encode("utf-8"), b"e" * 64)
            bad_release = json.loads(json.dumps(release))
            for item in bad_release["assets"]:
                if item["name"] == "SHA256SUMS":
                    item["size"] = len(bad_checksums)
                    item["digest"] = "sha256:" + hashlib.sha256(bad_checksums).hexdigest()

            def download_bad_checksums(url: str, expected_size: int, expected_sha256: str, max_bytes: int, attempts: int = 3) -> bytes:
                if url.endswith("/SHA256SUMS"):
                    return bad_checksums
                raise AssertionError(f"unexpected download after checksum mismatch: {url}")

            with patch.object(CANARY, "verify_checkout_and_tag", return_value=(SAMPLE_COMMIT, SAMPLE_COMMIT)):
                with patch.object(CANARY, "run_pin_release_check", return_value=None):
                    with patch.object(CANARY, "fetch_api_json", return_value=bad_release):
                        with patch.object(CANARY, "fetch_latest_release_metadata", return_value={"tag_name": "v0.7.14"}):
                            with patch.object(CANARY, "fetch_signed_node_latest_sha256", return_value=latest_sha):
                                with patch.object(CANARY, "download_anonymous_asset", side_effect=download_bad_checksums):
                                    with self.assertRaisesRegex(ValueError, "SHA256SUMS digest for arc-node-linux-x86_64"):
                                        CANARY.prepare_published_canary(
                                            repo_root=root,
                                            pins_path=pins_path,
                                            tag=SAMPLE_TAG,
                                            expected_linux_sha256=linux_sha,
                                            out_binary=root / "b3",
                                            receipt_path=root / "r3",
                                        )
            self.assertFalse((root / "b3").exists())


if __name__ == "__main__":
    unittest.main()
