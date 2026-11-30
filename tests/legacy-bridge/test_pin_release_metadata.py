from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from unittest.mock import patch
import urllib.error
import urllib.request


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("pin_release", ROOT / "scripts/legacy-bridge/pin-release.py")
PIN_RELEASE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PIN_RELEASE)


class ReleaseMetadataTests(unittest.TestCase):
    def test_authenticated_metadata_never_passes_credentials_to_asset_fetches(self):
        with patch.dict(os.environ, {"GH_TOKEN": "fixture-metadata-credential"}, clear=True):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = io.BytesIO(b'{"immutable": true}')
                self.assertEqual(PIN_RELEASE.release_metadata("v0.8.27"), {"immutable": True})
                request = build.return_value.open.call_args.args[0]
                self.assertEqual(request.full_url, "https://api.github.com/repos/FerrumVir/arc-chain/releases/tags/v0.8.27")
                self.assertEqual(request.get_header("Authorization"), "Bearer fixture-metadata-credential")
                self.assertIsInstance(build.call_args.args[0], PIN_RELEASE.RejectMetadataRedirects)
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = io.BytesIO(b"manifest")
                self.assertEqual(
                    PIN_RELEASE.fetch("https://github.com/FerrumVir/arc-chain/releases/download/v0.8.27/SHA256SUMS"),
                    b"manifest",
                )
                self.assertIsNone(build.return_value.open.call_args.args[0].get_header("Authorization"))
                self.assertIsInstance(build.call_args.args[0], PIN_RELEASE.SafeAssetRedirectHandler)

    def test_anonymous_metadata_and_api_failure_remain_explicit(self):
        with patch.dict(os.environ, {}, clear=True):
            with patch.object(urllib.request, "build_opener") as build:
                build.return_value.open.return_value = io.BytesIO(b'{}')
                self.assertEqual(PIN_RELEASE.release_metadata("v0.8.27"), {})
                self.assertIsNone(build.return_value.open.call_args.args[0].get_header("Authorization"))
                failure = urllib.error.HTTPError("https://api.github.com", 403, "rate limit exceeded", {}, None)
                build.return_value.open.side_effect = failure
                with self.assertRaises(urllib.error.HTTPError) as raised:
                    PIN_RELEASE.release_metadata("v0.8.27")
                self.assertIs(raised.exception, failure)

    def test_metadata_redirects_are_refused_for_both_origins(self):
        handler = PIN_RELEASE.RejectMetadataRedirects()
        request = urllib.request.Request("https://api.github.com/repos/FerrumVir/arc-chain/releases/tags/v0.8.27")
        for url in ("https://api.github.com/redirect", "https://example.invalid/redirect"):
            self.assertIsNone(handler.redirect_request(request, None, 302, "Found", {}, url))

    def test_oversized_metadata_is_rejected(self):
        with patch.object(urllib.request, "build_opener") as build:
            build.return_value.open.return_value = io.BytesIO(b" " * (4 * 1024 * 1024 + 1))
            with self.assertRaisesRegex(ValueError, "exceeds 4 MiB"):
                PIN_RELEASE.release_metadata("v0.8.27")

    def test_asset_fetch_enforces_origin_size_cap_and_safe_redirects(self):
        valid_url = "https://github.com/FerrumVir/arc-chain/releases/download/v0.8.27/SHA256SUMS"
        for bad_url in (
            "http://github.com/FerrumVir/arc-chain/releases/download/v0.8.27/SHA256SUMS",
            "https://github.com/OtherOrg/arc-chain/releases/download/v0.8.27/SHA256SUMS",
            "https://example.invalid/SHA256SUMS",
        ):
            with self.subTest(url=bad_url):
                with self.assertRaisesRegex(ValueError, "Release asset download must target"):
                    PIN_RELEASE.fetch(bad_url)

        with patch.object(urllib.request, "build_opener") as build:
            build.return_value.open.return_value = io.BytesIO(b"x" * 65)
            with self.assertRaisesRegex(ValueError, "exceeds 64 bytes"):
                PIN_RELEASE.fetch(valid_url, max_bytes=64)

        handler = PIN_RELEASE.SafeAssetRedirectHandler(max_redirects=2)
        orig = urllib.request.Request(
            valid_url,
            headers={"Authorization": "Bearer leak", "Cookie": "sid=leak", "User-Agent": "ua"},
        )
        for ok_target in (
            "https://release-assets.githubusercontent.com/github-production-release-asset/123",
            "https://github.com/FerrumVir/arc-chain/releases/download/v0.8.27/SHA256SUMS",
        ):
            redirected = handler.redirect_request(orig, None, 302, "Found", {}, ok_target)
            self.assertIsNotNone(redirected)
            self.assertIsNone(redirected.get_header("Authorization"))
            self.assertIsNone(redirected.get_header("Cookie"))
        self.assertIsNone(
            handler.redirect_request(
                orig,
                None,
                302,
                "Found",
                {},
                "https://objects.githubusercontent.com/exceeds-hop-cap",
            )
        )
        for bad_target in (
            "http://objects.githubusercontent.com/asset",
            "https://evil.example/asset",
            "https://github.com/OtherOrg/arc-chain/releases/download/v0.8.27/SHA256SUMS",
            "https://github.com/FerrumVir/arc-chain/archive/main.tar.gz",
            "https://user:pass@objects.githubusercontent.com/asset",
            "https://objects.githubusercontent.com:8443/asset",
            "https://objects.githubusercontent.com:bad/asset",
            "https://\uff41\uff42\uff43.githubusercontent.com/asset",
            "/relative/path",
        ):
            with self.subTest(target=bad_target):
                strict = PIN_RELEASE.SafeAssetRedirectHandler()
                self.assertIsNone(strict.redirect_request(orig, None, 302, "Found", {}, bad_target))

    def test_non_api_subprocesses_strip_tokens_and_set_timeouts(self):
        seen_calls: list[dict[str, object]] = []

        def fake_run(cmd, **kwargs):
            seen_calls.append({"cmd": list(cmd), **kwargs})
            return subprocess.CompletedProcess(cmd, 0, stdout=b"" if kwargs.get("text") is not True else "ok", stderr=b"")

        with patch.dict(os.environ, {"GH_TOKEN": "secret-1", "GITHUB_TOKEN": "secret-2"}, clear=False):
            with patch.object(PIN_RELEASE.subprocess, "run", side_effect=fake_run):
                self.assertEqual(PIN_RELEASE.git_show("v0.8.27", "install.sh"), "ok")
                PIN_RELEASE.verify_manifest(b"manifest", b"sig", "ssh-ed25519 AAAAfixture")

        self.assertEqual(len(seen_calls), 2)
        git_call, verify_call = seen_calls
        self.assertEqual(git_call["stdin"], subprocess.DEVNULL)
        self.assertEqual(git_call["timeout"], PIN_RELEASE.GIT_TIMEOUT_SECONDS)
        self.assertNotIn("GH_TOKEN", git_call["env"])
        self.assertNotIn("GITHUB_TOKEN", git_call["env"])
        self.assertEqual(verify_call["timeout"], PIN_RELEASE.VERIFY_TIMEOUT_SECONDS)
        self.assertNotIn("GH_TOKEN", verify_call["env"])
        self.assertNotIn("GITHUB_TOKEN", verify_call["env"])

        with patch.dict(os.environ, {"GH_TOKEN": "secret-1", "GITHUB_TOKEN": "secret-2"}, clear=False):
            PIN_RELEASE.scrub_tokens()
            self.assertNotIn("GH_TOKEN", os.environ)
            self.assertNotIn("GITHUB_TOKEN", os.environ)


class ShardWorkerPinExtractionTests(unittest.TestCase):
    SAMPLE_INSTALL_SH = "\n".join(
        [
            "SHARD_COORDINATOR_URL=https://149.28.153.31",
            "SHARD_COORDINATOR_ID=f521309b041da7aefc742548bdc002c31b47183aacfbbbf245ded09845d0415b",
            "SHARD_TRANSACTION_DOMAIN=3b9147e44d878646caf2d0729d06bd2e082b265e0525760595bd10605f37a10f",
            "SHARD_EXPECTED_MODEL_ID=934efc12a2ed8372a944e5aaedf059a8a0f42c0906f6b2f1fb3626bdeb1ffa67",
            "SHARD_REQUIRED_ADMITTED_LAYERS=6",
        ]
    ) + "\n"

    def test_extracts_valid_shard_pin_from_sample_and_repo_install_sh(self):
        parsed = PIN_RELEASE.parse_shard_worker_pin(self.SAMPLE_INSTALL_SH, "v0.8.27")
        self.assertEqual(
            parsed,
            {
                "coordinator_url": "https://149.28.153.31",
                "coordinator_id": "f521309b041da7aefc742548bdc002c31b47183aacfbbbf245ded09845d0415b",
                "transaction_domain": "3b9147e44d878646caf2d0729d06bd2e082b265e0525760595bd10605f37a10f",
                "expected_model_id": "934efc12a2ed8372a944e5aaedf059a8a0f42c0906f6b2f1fb3626bdeb1ffa67",
                "required_admitted_layers": 6,
            },
        )
        repo_install = (ROOT / "install.sh").read_text(encoding="utf-8")
        repo_parsed = PIN_RELEASE.parse_shard_worker_pin(repo_install, "worktree")
        self.assertEqual(repo_parsed, parsed)

    def test_rejects_missing_or_duplicate_shard_assignments(self):
        for var in (
            "SHARD_COORDINATOR_URL",
            "SHARD_COORDINATOR_ID",
            "SHARD_TRANSACTION_DOMAIN",
            "SHARD_EXPECTED_MODEL_ID",
            "SHARD_REQUIRED_ADMITTED_LAYERS",
        ):
            missing = "\n".join(
                line for line in self.SAMPLE_INSTALL_SH.splitlines() if not line.startswith(f"{var}=")
            ) + "\n"
            with self.assertRaisesRegex(ValueError, var):
                PIN_RELEASE.parse_shard_worker_pin(missing, "v0.8.27")

            duplicate = self.SAMPLE_INSTALL_SH + f"{var}=extra\n"
            with self.assertRaisesRegex(ValueError, var):
                PIN_RELEASE.parse_shard_worker_pin(duplicate, "v0.8.27")

    def test_rejects_invalid_coordinator_urls_digests_and_layer_floors(self):
        for bad_url in (
            "http://149.28.153.31",
            "https://149.28.153.31/",
            "https://149.28.153.31/api",
            "https://149.28.153.31?x=1",
            "https://149.28.153.31#frag",
            "https://user@149.28.153.31",
            "https://user:pass@149.28.153.31",
            "https://149.28.153.31:0",
            "https://149.28.153.31:0443",
            "https://999.28.153.31",
        ):
            tampered = self.SAMPLE_INSTALL_SH.replace("https://149.28.153.31", bad_url)
            with self.assertRaisesRegex(ValueError, "SHARD_COORDINATOR_URL", msg=bad_url):
                PIN_RELEASE.parse_shard_worker_pin(tampered, "v0.8.27")

        for field, original in (
            ("SHARD_COORDINATOR_ID", "f521309b041da7aefc742548bdc002c31b47183aacfbbbf245ded09845d0415b"),
            ("SHARD_TRANSACTION_DOMAIN", "3b9147e44d878646caf2d0729d06bd2e082b265e0525760595bd10605f37a10f"),
            ("SHARD_EXPECTED_MODEL_ID", "934efc12a2ed8372a944e5aaedf059a8a0f42c0906f6b2f1fb3626bdeb1ffa67"),
        ):
            for bad_digest in ("0" * 64, "a" * 63, "A" * 64):
                tampered = self.SAMPLE_INSTALL_SH.replace(original, bad_digest)
                with self.assertRaisesRegex(ValueError, field, msg=f"{field}={bad_digest}"):
                    PIN_RELEASE.parse_shard_worker_pin(tampered, "v0.8.27")

        for bad_layers in ("0", "1", "5", "06", "six"):
            tampered = self.SAMPLE_INSTALL_SH.replace(
                "SHARD_REQUIRED_ADMITTED_LAYERS=6",
                f"SHARD_REQUIRED_ADMITTED_LAYERS={bad_layers}",
            )
            with self.assertRaisesRegex(ValueError, "SHARD_REQUIRED_ADMITTED_LAYERS", msg=bad_layers):
                PIN_RELEASE.parse_shard_worker_pin(tampered, "v0.8.27")


class HandoffDesktopTagAndAssemblyTests(unittest.TestCase):
    def make_pins(self, tag: str = "v0.8.27", *, privacy_safe: bool = True) -> dict:
        return {
            "schema": "arc.legacy-bridge.pins.v1",
            "bridge_version": "0.7.15",
            "repository": PIN_RELEASE.REPOSITORY,
            "node_release": {
                "tag": tag,
                "version": tag.removeprefix("v"),
                "commit": "a" * 40,
                "worker_names_privacy_safe": privacy_safe,
            },
        }

    def make_latest_json(self, tag: str = "v0.8.27", *, url_tag: str | None = None) -> dict:
        target = url_tag or tag
        return {
            "version": tag.removeprefix("v"),
            "platforms": {
                platform: {
                    "url": f"{PIN_RELEASE.DOWNLOAD_BASE}/{target}/arc-desktop-{platform}.tar.gz",
                    "signature": f"sig-{platform}",
                }
                for platform in PIN_RELEASE.DESKTOP_UPDATER_PLATFORMS
            },
        }

    def stage_release_dir(self, root: Path, latest: dict) -> Path:
        release_dir = root / "handoff" / "v0.7.15"
        release_dir.mkdir(parents=True, exist_ok=True)
        for asset in PIN_RELEASE.HANDOFF_LAUNCHER_ASSETS:
            (release_dir / asset).write_bytes(f"launcher-bytes:{asset}\n".encode("utf-8"))
        (release_dir / "latest.json").write_text(json.dumps(latest, indent=2) + "\n", encoding="utf-8")
        return release_dir

    def run_cli(self, argv: list[str]) -> tuple[int, str, str]:
        stdout = io.StringIO()
        stderr = io.StringIO()
        with patch.object(PIN_RELEASE.sys, "stdout", stdout), patch.object(PIN_RELEASE.sys, "stderr", stderr):
            code = PIN_RELEASE.main(argv)
        return code, stdout.getvalue(), stderr.getvalue()

    def workflow_job(self, workflow: str, name: str) -> str:
        match = re.search(
            rf"(?ms)^  {re.escape(name)}:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n|\Z)",
            workflow,
        )
        self.assertIsNotNone(match, f"missing workflow job {name}")
        return match.group(0)

    def test_resolve_desktop_tag_defaults_to_active_pins_and_rejects_mismatches(self):
        checked_in_tag = json.loads(PIN_RELEASE.PINS.read_text(encoding="utf-8"))["node_release"]["tag"]
        with patch.object(PIN_RELEASE.subprocess, "run", side_effect=AssertionError("must not shell out")):
            with patch.object(urllib.request, "build_opener", side_effect=AssertionError("must not fetch")):
                self.assertEqual(PIN_RELEASE.resolve_desktop_tag(PIN_RELEASE.PINS, None), checked_in_tag)
                self.assertEqual(PIN_RELEASE.resolve_desktop_tag(PIN_RELEASE.PINS, ""), checked_in_tag)
                self.assertEqual(PIN_RELEASE.resolve_desktop_tag(PIN_RELEASE.PINS, checked_in_tag), checked_in_tag)

                code, out, err = self.run_cli(["--resolve-desktop-tag", "--requested-desktop-tag="])
                self.assertEqual((code, out, err), (0, f"{checked_in_tag}\n", ""))

                code, out, err = self.run_cli(
                    ["--resolve-desktop-tag", f"--requested-desktop-tag={checked_in_tag}"]
                )
                self.assertEqual((code, out, err), (0, f"{checked_in_tag}\n", ""))

                with tempfile.TemporaryDirectory() as directory:
                    root = Path(directory).resolve()
                    pins_27 = root / "pins-27.json"
                    pins_28 = root / "pins-28.json"
                    pins_27.write_text(json.dumps(self.make_pins("v0.8.27")) + "\n", encoding="utf-8")
                    pins_28.write_text(json.dumps(self.make_pins("v0.8.28")) + "\n", encoding="utf-8")

                    self.assertEqual(PIN_RELEASE.resolve_desktop_tag(pins_27, ""), "v0.8.27")
                    self.assertEqual(PIN_RELEASE.resolve_desktop_tag(pins_27, "v0.8.27"), "v0.8.27")
                    self.assertEqual(PIN_RELEASE.resolve_desktop_tag(pins_28, ""), "v0.8.28")
                    self.assertEqual(PIN_RELEASE.resolve_desktop_tag(pins_28, "v0.8.28"), "v0.8.28")

                    with self.assertRaisesRegex(ValueError, "differs from pinned node release v0.8.27"):
                        PIN_RELEASE.resolve_desktop_tag(pins_27, "v0.8.28")
                    code, out, err = self.run_cli(
                        [
                            "--resolve-desktop-tag",
                            "--pins",
                            str(pins_27),
                            "--requested-desktop-tag=v0.8.28",
                        ]
                    )
                    self.assertEqual(code, 1)
                    self.assertEqual(out, "")
                    self.assertIn("v0.8.28", err)
                    self.assertIn("v0.8.27", err)

                    with self.assertRaisesRegex(ValueError, "differs from pinned node release v0.8.28"):
                        PIN_RELEASE.resolve_desktop_tag(pins_28, "v0.8.27")
                    code, out, err = self.run_cli(
                        [
                            "--resolve-desktop-tag",
                            "--pins",
                            str(pins_28),
                            "--requested-desktop-tag=v0.8.27",
                        ]
                    )
                    self.assertEqual(code, 1)
                    self.assertEqual(out, "")

                    for bad_tag in ("v0.7.14", "0.8.27", "v0.8.027", " v0.8.27", "v0.8.27\n", "-v0.8.27", "main"):
                        with self.subTest(bad_tag=bad_tag):
                            with self.assertRaises(ValueError):
                                PIN_RELEASE.resolve_desktop_tag(pins_27, bad_tag)
                            code, out, err = self.run_cli(
                                [
                                    "--resolve-desktop-tag",
                                    "--pins",
                                    str(pins_27),
                                    f"--requested-desktop-tag={bad_tag}",
                                ]
                            )
                            self.assertEqual(code, 1)
                            self.assertEqual(out, "")
                            self.assertTrue(err.startswith("ERROR:"))

    def test_assemble_handoff_real_path_enforces_exact_desktop_tag_binding(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pins_path = root / "active.json"
            pins_path.write_text(json.dumps(self.make_pins("v0.8.27", privacy_safe=True)) + "\n", encoding="utf-8")

            ok_root = root / "match"
            ok_release = self.stage_release_dir(ok_root, self.make_latest_json("v0.8.27"))
            ok_handoff = ok_root / "handoff"
            code, out, err = self.run_cli(
                [
                    "--assemble-handoff",
                    "--pins",
                    str(pins_path),
                    "--release-dir",
                    str(ok_release),
                    "--handoff-dir",
                    str(ok_handoff),
                    "--automatic-activation",
                    "true",
                    "--source-commit",
                    "b" * 40,
                    "--workflow-run",
                    "12345/1",
                ]
            )
            self.assertEqual(code, 0, err)
            self.assertEqual(err, "")
            saved_provenance = json.loads((ok_handoff / "legacy-bridge-provenance.json").read_text(encoding="utf-8"))
            self.assertEqual(json.loads(out), saved_provenance)
            self.assertEqual(saved_provenance["schema"], "arc.legacy-bridge.handoff.v1")
            self.assertEqual(saved_provenance["bridge_tag"], "v0.7.15")
            self.assertEqual(saved_provenance["pinned_node_release"], "v0.8.27")
            self.assertEqual(saved_provenance["desktop_release"], "v0.8.27")
            self.assertIs(saved_provenance["eligible_for_latest"], True)
            self.assertIs(saved_provenance["automatic_activation"], True)
            self.assertEqual(saved_provenance["blockers"], [])
            self.assertEqual(set(saved_provenance["assets"]), PIN_RELEASE.HANDOFF_REQUIRED_ASSETS)
            self.assertEqual(
                saved_provenance["assets"]["latest.json"],
                hashlib.sha256((ok_release / "latest.json").read_bytes()).hexdigest(),
            )
            notes = (ok_handoff / "RELEASE-NOTES.md").read_text(encoding="utf-8")
            self.assertIn("arc-node 0.8.27", notes)
            self.assertIn("ARC Node 0.8.27", notes)
            self.assertIn("activate compute automatically", notes)
            self.assertNotIn("asks once", notes)
            self.assertNotIn("off until you opt in", notes)

            blocked_pins = root / "unsafe.json"
            blocked_pins.write_text(
                json.dumps(self.make_pins("v0.8.27", privacy_safe=False)) + "\n", encoding="utf-8"
            )
            blocked_handoff = root / "blocked" / "handoff"
            blocked = PIN_RELEASE.assemble_handoff(
                blocked_pins,
                ok_release,
                blocked_handoff,
                automatic_activation=False,
                source_commit="b" * 40,
                workflow_run="12345/2",
            )
            self.assertIs(blocked["eligible_for_latest"], False)
            self.assertEqual(len(blocked["blockers"]), 2)

            mismatch_root = root / "mismatch"
            mismatch_release = self.stage_release_dir(mismatch_root, self.make_latest_json("v0.8.28"))
            mismatch_handoff = mismatch_root / "handoff"
            code, out, err = self.run_cli(
                [
                    "--assemble-handoff",
                    "--pins",
                    str(pins_path),
                    "--release-dir",
                    str(mismatch_release),
                    "--handoff-dir",
                    str(mismatch_handoff),
                    "--automatic-activation",
                    "true",
                    "--source-commit",
                    "b" * 40,
                    "--workflow-run",
                    "12345/3",
                ]
            )
            self.assertEqual(code, 1)
            self.assertEqual(out, "")
            self.assertIn("v0.8.28", err)
            self.assertIn("v0.8.27", err)
            self.assertFalse((mismatch_handoff / "legacy-bridge-provenance.json").exists())
            self.assertFalse((mismatch_handoff / "RELEASE-NOTES.md").exists())

            with self.assertRaisesRegex(ValueError, "differs from pinned node release v0.8.27"):
                PIN_RELEASE.assemble_handoff(
                    pins_path,
                    mismatch_release,
                    mismatch_handoff,
                    automatic_activation=True,
                    source_commit="b" * 40,
                    workflow_run="12345/3",
                )

            bad_url_root = root / "bad-url"
            bad_url_release = self.stage_release_dir(
                bad_url_root, self.make_latest_json("v0.8.27", url_tag="v0.8.28")
            )
            bad_url_handoff = bad_url_root / "handoff"
            code, out, err = self.run_cli(
                [
                    "--assemble-handoff",
                    "--pins",
                    str(pins_path),
                    "--release-dir",
                    str(bad_url_release),
                    "--handoff-dir",
                    str(bad_url_handoff),
                    "--automatic-activation",
                    "true",
                    "--source-commit",
                    "b" * 40,
                    "--workflow-run",
                    "12345/4",
                ]
            )
            self.assertEqual(code, 1)
            self.assertEqual(out, "")
            self.assertIn("does not target", err)
            self.assertFalse((bad_url_handoff / "legacy-bridge-provenance.json").exists())
            self.assertFalse((bad_url_handoff / "RELEASE-NOTES.md").exists())

            missing_root = root / "missing-asset"
            missing_release = self.stage_release_dir(missing_root, self.make_latest_json("v0.8.27"))
            (missing_release / "arc-node-linux-aarch64").unlink()
            missing_handoff = missing_root / "handoff"
            with self.assertRaisesRegex(ValueError, "missing required assets"):
                PIN_RELEASE.assemble_handoff(
                    pins_path,
                    missing_release,
                    missing_handoff,
                    automatic_activation=True,
                    source_commit="b" * 40,
                    workflow_run="12345/5",
                )
            self.assertFalse((missing_handoff / "legacy-bridge-provenance.json").exists())

            extra_root = root / "extra-asset"
            extra_release = self.stage_release_dir(extra_root, self.make_latest_json("v0.8.27"))
            (extra_release / "unexpected.bin").write_bytes(b"extra")
            extra_handoff = extra_root / "handoff"
            with self.assertRaisesRegex(ValueError, "unexpected release asset"):
                PIN_RELEASE.assemble_handoff(
                    pins_path,
                    extra_release,
                    extra_handoff,
                    automatic_activation=True,
                    source_commit="b" * 40,
                    workflow_run="12345/6",
                )
            self.assertFalse((extra_handoff / "legacy-bridge-provenance.json").exists())

    def test_handoff_cannot_publish_a_repeat_opt_in_release_as_automatic(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pins_path = root / "active.json"
            pins_path.write_text(
                json.dumps(self.make_pins("v0.8.29", privacy_safe=True)) + "\n",
                encoding="utf-8",
            )
            release = self.stage_release_dir(root, self.make_latest_json("v0.8.29"))
            blocked = PIN_RELEASE.assemble_handoff(
                pins_path,
                release,
                root / "blocked",
                automatic_activation=False,
                source_commit="b" * 40,
                workflow_run="12345/1",
            )
            self.assertIs(blocked["eligible_for_latest"], False)
            self.assertIs(blocked["automatic_activation"], False)
            self.assertEqual(len(blocked["blockers"]), 1)
            self.assertIn("automatic installed-worker activation contract", blocked["blockers"][0])
            for invalid in (None, 0, 1, "true", "false", [], {}):
                with self.subTest(invalid=invalid):
                    invalid_handoff = root / "invalid"
                    with self.assertRaisesRegex(ValueError, "automatic_activation must be a boolean"):
                        PIN_RELEASE.assemble_handoff(
                            pins_path,
                            release,
                            invalid_handoff,
                            automatic_activation=invalid,
                            source_commit="b" * 40,
                            workflow_run="12345/1",
                        )
                    self.assertFalse(invalid_handoff.exists())

    def test_desktop_activation_source_contract_rejects_old_holds_and_missing_recovery(self):
        sources = {
            "desktop/package.json": '{"version":"0.8.29"}',
            "desktop/src/App.tsx": "<ComputePromptDialog />",
            "desktop/src/lib/tauri.ts": "setComputeContribution",
            "desktop/src-tauri/src/lib.rs": (
                "apply_compute_default(); promote_consented_install_on_startup(); "
                "background_promotion::run_retry_loop();"
            ),
            "desktop/src-tauri/src/legacy_upgrade.rs": "v07-desktop-stores.json",
            "desktop/src-tauri/src/commands.rs": "compute_consent; store.save_to();",
            "desktop/src-tauri/src/background_promotion.rs": "Inactive; schedule.after_tick();",
        }
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for relative, contents in sources.items():
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(contents, encoding="utf-8")
            proof = PIN_RELEASE.check_desktop_activation_source(root, "v0.8.29")
            self.assertIs(proof["automatic_activation"], True)
            self.assertIn("source contract", proof["evidence_scope"])
            self.assertEqual(set(proof["source_sha256"]), set(sources))
            regressions = (
                ("desktop/src/App.tsx", "<LegacyUpgradeDialog />"),
                ("desktop/src/lib/tauri.ts", "load_legacy_compute_question"),
                ("desktop/src-tauri/src/lib.rs", sources["desktop/src-tauri/src/lib.rs"] + "hold_at_startup();"),
                ("desktop/src-tauri/src/background_promotion.rs", "if outcome.ends_loop() { return; }"),
                ("desktop/src-tauri/src/lib.rs", "apply_compute_default();"),
                ("desktop/src-tauri/src/legacy_upgrade.rs", ""),
                ("desktop/package.json", '{"version":"0.8.28"}'),
            )
            for relative, contents in regressions:
                with self.subTest(relative=relative, contents=contents):
                    path = root / relative
                    path.write_text(contents, encoding="utf-8")
                    with self.assertRaises(ValueError):
                        PIN_RELEASE.check_desktop_activation_source(root, "v0.8.29")
                    path.write_text(sources[relative], encoding="utf-8")
            workflow = (ROOT / ".github/workflows/legacy-bridge-release-assets.yml").read_text(encoding="utf-8")
            self.assertIn('--check-desktop-activation', self.workflow_job(workflow, "desktop"))
            self.assertIn('git archive "$DESKTOP_TAG"', self.workflow_job(workflow, "desktop"))
            self.assertIn('--automatic-activation "$automatic_activation"', self.workflow_job(workflow, "assemble"))
            self.assertNotIn("has-consent-question", workflow)

    def test_pin_release_write_updates_only_pins_file_not_fixtures(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            pins_path = root / "pins" / "active.json"
            pins_path.parent.mkdir(parents=True)
            pins_path.write_text(json.dumps(self.make_pins("v0.8.27")) + "\n", encoding="utf-8")
            fixture_dir = root / "fixtures" / "v0.8.27"
            fixture_dir.mkdir(parents=True)
            fixture_manifest = fixture_dir / "SHA256SUMS"
            fixture_manifest.write_bytes(b"pinned-v0827-fixture\n")

            with patch.object(
                PIN_RELEASE.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(["git"], 0, stdout="", stderr=""),
            ):
                with patch.object(PIN_RELEASE, "build_pins", return_value=self.make_pins("v0.8.28")):
                    code, out, err = self.run_cli(
                        ["--tag", "v0.8.28", "--write", "--pins", str(pins_path)]
                    )
            self.assertEqual(code, 0, err)
            self.assertIn("for v0.8.28", out)
            self.assertEqual(
                json.loads(pins_path.read_text(encoding="utf-8"))["node_release"]["tag"],
                "v0.8.28",
            )
            self.assertEqual(fixture_manifest.read_bytes(), b"pinned-v0827-fixture\n")
            self.assertFalse((root / "fixtures" / "v0.8.28").exists())

    def test_legacy_bridge_workflows_bind_desktop_tag_and_neutral_unit_label(self):
        release_wf = (ROOT / ".github/workflows/legacy-bridge-release-assets.yml").read_text(encoding="utf-8")
        self.assertIsNone(re.search(r"DESKTOP_TAG\s*:.*v0\.8\.", release_wf))

        pins_job = self.workflow_job(release_wf, "pins")
        resolve_cmd = "scripts/legacy-bridge/pin-release.py --resolve-desktop-tag"
        check_cmd = "scripts/legacy-bridge/pin-release.py --check"
        self.assertIn(resolve_cmd, pins_job)
        self.assertIn(check_cmd, pins_job)
        self.assertLess(pins_job.index(resolve_cmd), pins_job.index(check_cmd))
        self.assertIn("python3 tests/legacy-bridge/test_pin_release_metadata.py -v", pins_job)

        build_job = self.workflow_job(release_wf, "build")
        self.assertIn("needs: [pins]", build_job)

        desktop_job = self.workflow_job(release_wf, "desktop")
        self.assertIn("needs: [pins]", desktop_job)
        self.assertIn(resolve_cmd, desktop_job)
        resolve_pos = desktop_job.index(resolve_cmd)
        for network_or_sig_marker in ("git fetch", "gh api", "curl -fsSL", "tauri-updater-verifier"):
            self.assertLess(resolve_pos, desktop_job.index(network_or_sig_marker), network_or_sig_marker)

        assemble_job = self.workflow_job(release_wf, "assemble")
        self.assertIn("needs: [pins, build, desktop]", assemble_job)
        self.assertIn("scripts/legacy-bridge/pin-release.py", assemble_job)
        self.assertIn("--assemble-handoff", assemble_job)

        for match in re.finditer(
            r"(?ms)^        run: \|\n(.*?)(?=^      - |^  [A-Za-z0-9_-]+:\n|\Z)", release_wf
        ):
            self.assertNotIn("${{ inputs.", match.group(1))
        for line in release_wf.splitlines():
            if line.lstrip().startswith("run:"):
                self.assertNotIn("${{ inputs.", line)

        bridge_wf = (ROOT / ".github/workflows/legacy-bridge.yml").read_text(encoding="utf-8")
        unit_job = self.workflow_job(bridge_wf, "unit")
        unit_label = re.search(r"name:\s*(Unit tests[^\n]+)", unit_job)
        self.assertIsNotNone(unit_label)
        self.assertNotIn("v0.8.", unit_label.group(1))
        scripts_job = self.workflow_job(bridge_wf, "scripts")
        self.assertIn("scripts/legacy-bridge/pin-release.py", scripts_job)
        self.assertIn("python3 tests/legacy-bridge/test_pin_release_metadata.py -v", scripts_job)


if __name__ == "__main__":
    unittest.main()
