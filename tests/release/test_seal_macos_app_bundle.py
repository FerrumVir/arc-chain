#!/usr/bin/env python3

from __future__ import annotations

from collections.abc import Callable
import contextlib
import errno
import hashlib
import importlib.util
import io
import json
import os
import plistlib
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT = REPO_ROOT / "scripts/release/seal_macos_app_bundle.py"
SPEC = importlib.util.spec_from_file_location("seal_macos_app_bundle", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
seal = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(seal)


class _FakeClock:
    def __init__(self, start: float = 1000.0) -> None:
        self.now = start
        self.sleeps: list[float] = []

    def monotonic(self) -> float:
        return self.now

    def advance(self, seconds: float) -> None:
        self.now += seconds

    def sleep(self, seconds: float) -> None:
        self.sleeps.append(seconds)
        self.now += seconds


class BundleSealingTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bundle = self.root / "bundle"
        self.macos = self.bundle / "macos"
        self.dmg_dir = self.bundle / "dmg"
        app = self.macos / seal.APP_NAME
        executable = app / "Contents/MacOS/arc-desktop"
        executable.parent.mkdir(parents=True)
        executable.write_bytes(b"fixture executable")
        executable.chmod(0o755)
        (app / "Contents/Resources").mkdir()
        (app / "Contents/Resources/config.txt").write_text("resource\n")
        self.expected_version = seal.expected_app_version()
        self.write_info_plist(version=self.expected_version)
        self.archive = self.macos / "ARC Node.app.tar.gz"
        self.archive.write_bytes(b"old archive")
        self.dmg_dir.mkdir()
        self.dmg = self.dmg_dir / "ARC Node.dmg"
        self.dmg.write_bytes(b"old disk image")
        self.tools = self.root / "tools"
        self.tools.mkdir()
        seal.CODE_SIGN = self.tools / "codesign"
        seal.HDITIL = self.tools / "hdiutil"
        seal.TAR = Path("/usr/bin/tar")
        seal.CODE_SIGN.touch()
        seal.HDITIL.touch()
        self.commands: list[list[str]] = []
        self.dmg_source: Path | None = None
        self._repo_counter = 0

    def write_info_plist(
        self,
        *,
        identifier: str = seal.APP_IDENTIFIER,
        version: str | None = None,
        executable: str = seal.EXECUTABLE_NAME,
    ) -> None:
        info = self.macos / seal.APP_NAME / "Contents/Info.plist"
        payload: dict[str, object] = {
            "CFBundleIdentifier": identifier,
            "CFBundleExecutable": executable,
        }
        if version is not None:
            payload["CFBundleShortVersionString"] = version
        info.write_bytes(plistlib.dumps(payload))

    def make_repo_fixture(self, content: str | None) -> Path:
        self._repo_counter += 1
        repo = self.root / f"repo-{self._repo_counter}"
        config = repo / "desktop/src-tauri/tauri.conf.json"
        config.parent.mkdir(parents=True, exist_ok=True)
        if content is not None:
            config.write_text(content, encoding="utf-8")
        return repo

    def make_verify_error(
        self,
        dmg_path: Path,
        *,
        returncode: int = 1,
        stdout: bytes = b"",
        stderr: bytes | None = None,
        cmd: list[str] | None = None,
    ) -> seal.CommandFailedError:
        command = [str(seal.HDITIL), "verify", str(dmg_path)] if cmd is None else cmd
        if stderr is None:
            stderr = (
                f'hdiutil: verify: unable to recognize "{dmg_path}" as a disk image. '
                "(Resource temporarily unavailable)\n"
                "hdiutil: verify failed - Resource temporarily unavailable\n"
            ).encode("utf-8")
        raw = subprocess.CalledProcessError(returncode, command, output=stdout, stderr=stderr)
        error = seal.CommandFailedError(raw)
        error.__cause__ = raw
        return error

    def diagnostic_notes_text(self, error: BaseException, stderr_capture: io.StringIO) -> str:
        if hasattr(error, "add_note"):
            return "\n".join(getattr(error, "__notes__", ()))
        return stderr_capture.getvalue()

    def fake_run(self, command: list[str], *, env=None, timeout=None):
        self.commands.append(command)
        if command[0] == str(seal.CODE_SIGN):
            if "--sign" in command:
                app = Path(command[-1])
                code_resources = app / "Contents/_CodeSignature/CodeResources"
                code_resources.parent.mkdir(parents=True, exist_ok=True)
                code_resources.write_text("adhoc resource seal\n")
            else:
                app = Path(command[-1])
                self.assertTrue((app / "Contents/_CodeSignature/CodeResources").is_file())
            return subprocess.CompletedProcess(command, 0, b"", b"")
        if command[0] == str(seal.TAR):
            return subprocess.run(command, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  timeout=30, env=env)
        if command[0] == str(seal.HDITIL):
            if command[1] == "create":
                src = Path(command[command.index("-srcfolder") + 1])
                target = Path(command[-1])
                self.dmg_source = src
                target.write_bytes(b"new verified disk image")
            elif command[1] == "verify":
                self.assertTrue(Path(command[-1]).is_file())
            elif command[1] == "attach":
                mount = Path(command[command.index("-mountpoint") + 1])
                assert self.dmg_source is not None
                shutil.copytree(self.dmg_source / seal.APP_NAME, mount / seal.APP_NAME,
                                symlinks=True)
            elif command[1] != "detach":
                self.fail(f"unexpected hdiutil command: {command}")
            return subprocess.CompletedProcess(command, 0, b"", b"")
        self.fail(f"unexpected command: {command}")

    def test_seals_before_rebuilding_archive_and_dmg_and_verifies_all_copies(self) -> None:
        with mock.patch.object(seal, "run", side_effect=self.fake_run):
            with mock.patch.object(seal.time, "sleep") as sleep_mock:
                receipt = seal.seal_and_repackage(self.bundle)
        sleep_mock.assert_not_called()

        self.assertEqual(receipt["executable_sha256"], hashlib.sha256(b"fixture executable").hexdigest())
        self.assertNotEqual(self.archive.read_bytes(), b"old archive")
        self.assertNotEqual(self.dmg.read_bytes(), b"old disk image")
        self.assertTrue((self.macos / seal.APP_NAME / "Contents/_CodeSignature/CodeResources").exists())
        sign_at = next(i for i, command in enumerate(self.commands) if "--sign" in command)
        archive_create_at = next(i for i, command in enumerate(self.commands)
                                 if command[0] == str(seal.TAR) and "-czf" in command)
        dmg_create_at = next(i for i, command in enumerate(self.commands)
                             if command[0] == str(seal.HDITIL) and command[1] == "create")
        self.assertLess(sign_at, archive_create_at)
        self.assertLess(sign_at, dmg_create_at)
        verify_targets = [Path(command[-1]) for command in self.commands
                          if command[0] == str(seal.CODE_SIGN) and "--verify" in command]
        self.assertGreaterEqual(len(verify_targets), 4)
        self.assertEqual({target.name for target in verify_targets}, {seal.APP_NAME})

    def test_wrong_app_identity_fails_before_signing_or_replacing_packages(self) -> None:
        info = self.macos / seal.APP_NAME / "Contents/Info.plist"
        info.write_bytes(plistlib.dumps({
            "CFBundleIdentifier": "wrong.identifier",
            "CFBundleShortVersionString": self.expected_version,
            "CFBundleExecutable": seal.EXECUTABLE_NAME,
        }))
        with mock.patch.object(seal, "run", side_effect=self.fake_run):
            with self.assertRaisesRegex(RuntimeError, "identity/version/executable"):
                seal.seal_and_repackage(self.bundle)
        self.assertEqual(self.commands, [])
        self.assertEqual(self.archive.read_bytes(), b"old archive")
        self.assertEqual(self.dmg.read_bytes(), b"old disk image")

    def test_expected_app_version_derived_from_repo_tauri_config(self) -> None:
        config = json.loads((REPO_ROOT / "desktop/src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(seal.expected_app_version(), config["version"])
        self.assertFalse(hasattr(seal, "APP_VERSION"))

    def test_rejects_stale_and_new_version_mismatch_and_accepts_bumped_release(self) -> None:
        bumped_repo = self.make_repo_fixture(json.dumps({
            "productName": "ARC Node",
            "identifier": seal.APP_IDENTIFIER,
            "version": "0.8.24",
        }))
        stale_repo = self.make_repo_fixture(json.dumps({
            "productName": "ARC Node",
            "identifier": seal.APP_IDENTIFIER,
            "version": "0.8.23",
        }))

        for label, repo, bundle_version in (
            ("stale-bundle-vs-new-config", bumped_repo, "0.8.23"),
            ("new-bundle-vs-stale-config", stale_repo, "0.8.24"),
            ("ahead-bundle-vs-new-config", bumped_repo, "0.8.25"),
            ("missing-bundle-version", bumped_repo, None),
        ):
            with self.subTest(case=label):
                self.commands.clear()
                self.write_info_plist(version=bundle_version)
                with mock.patch.object(seal, "REPO_ROOT", repo):
                    with mock.patch.object(seal, "run", side_effect=self.fake_run):
                        with self.assertRaisesRegex(RuntimeError, "identity/version/executable"):
                            seal.seal_and_repackage(self.bundle)
                self.assertEqual(self.commands, [])
                self.assertEqual(self.archive.read_bytes(), b"old archive")
                self.assertEqual(self.dmg.read_bytes(), b"old disk image")

        self.commands.clear()
        self.write_info_plist(version="0.8.24")
        with mock.patch.object(seal, "REPO_ROOT", bumped_repo):
            with mock.patch.object(seal, "run", side_effect=self.fake_run):
                receipt = seal.seal_and_repackage(self.bundle)
        self.assertEqual(receipt["executable_sha256"], hashlib.sha256(b"fixture executable").hexdigest())
        self.assertNotEqual(self.archive.read_bytes(), b"old archive")
        self.assertNotEqual(self.dmg.read_bytes(), b"old disk image")

    def test_invalid_release_version_configuration_fails_closed(self) -> None:
        invalid_versions: list[tuple[str, object]] = [
            ("missing", ...),
            ("none", None),
            ("empty", ""),
            ("integer", 824),
            ("v-prefix", "v0.8.24"),
            ("two-part", "0.8"),
            ("four-part", "0.8.24.1"),
            ("prerelease", "0.8.24-rc.1"),
            ("build-metadata", "0.8.24+build.1"),
            ("leading-zero", "0.08.24"),
            ("trailing-newline", "0.8.24\n"),
            ("whitespace", " 0.8.24 "),
        ]
        for label, bad_version in invalid_versions:
            with self.subTest(version_case=label):
                self.commands.clear()
                document: dict[str, object] = {
                    "productName": "ARC Node",
                    "identifier": seal.APP_IDENTIFIER,
                }
                if bad_version is not ...:
                    document["version"] = bad_version
                repo = self.make_repo_fixture(json.dumps(document))
                self.write_info_plist(version=bad_version if isinstance(bad_version, str) else "0.8.24")
                with mock.patch.object(seal, "REPO_ROOT", repo):
                    with mock.patch.object(seal, "run", side_effect=self.fake_run):
                        with self.assertRaisesRegex(RuntimeError, "strict MAJOR.MINOR.PATCH"):
                            seal.seal_and_repackage(self.bundle)
                self.assertEqual(self.commands, [])
                self.assertEqual(self.archive.read_bytes(), b"old archive")
                self.assertEqual(self.dmg.read_bytes(), b"old disk image")

        self.write_info_plist(version="0.8.24")
        invalid_configs: list[tuple[str, str | None, str]] = [
            ("missing-file", None, "missing or symlinked"),
            ("invalid-json", "{invalid", "invalid JSON"),
            ("non-object-json", "[]", "JSON object"),
            ("missing-identifier", json.dumps({"productName": "ARC Node", "version": "0.8.24"}), "identity"),
            ("wrong-identifier", json.dumps({
                "productName": "ARC Node",
                "identifier": "network.arc.other",
                "version": "0.8.24",
            }), "identity"),
            ("missing-product-name", json.dumps({"identifier": seal.APP_IDENTIFIER, "version": "0.8.24"}), "identity"),
            ("wrong-product-name", json.dumps({
                "productName": "Other App",
                "identifier": seal.APP_IDENTIFIER,
                "version": "0.8.24",
            }), "identity"),
        ]
        for label, raw_content, pattern in invalid_configs:
            with self.subTest(config_case=label):
                self.commands.clear()
                repo = self.make_repo_fixture(raw_content)
                with mock.patch.object(seal, "REPO_ROOT", repo):
                    with mock.patch.object(seal, "run", side_effect=self.fake_run):
                        with self.assertRaisesRegex(RuntimeError, pattern):
                            seal.seal_and_repackage(self.bundle)
                self.assertEqual(self.commands, [])
                self.assertEqual(self.archive.read_bytes(), b"old archive")
                self.assertEqual(self.dmg.read_bytes(), b"old disk image")

        external_dir = self.root / "external-src-tauri"
        external_dir.mkdir()
        external_config = external_dir / "tauri.conf.json"
        external_config.write_text(json.dumps({
            "productName": "ARC Node",
            "identifier": seal.APP_IDENTIFIER,
            "version": "0.8.24",
        }), encoding="utf-8")

        symlink_file_repo = self.make_repo_fixture(None)
        (symlink_file_repo / "desktop/src-tauri/tauri.conf.json").symlink_to(external_config)

        symlink_dir_repo = self.root / "repo-symlink-dir"
        (symlink_dir_repo / "desktop").mkdir(parents=True)
        (symlink_dir_repo / "desktop/src-tauri").symlink_to(external_dir)

        for label, repo, pattern in (
            ("symlinked-config-file", symlink_file_repo, "missing or symlinked"),
            ("symlinked-config-parent", symlink_dir_repo, "repository boundary"),
        ):
            with self.subTest(symlink_case=label):
                self.commands.clear()
                with mock.patch.object(seal, "REPO_ROOT", repo):
                    with mock.patch.object(seal, "run", side_effect=self.fake_run):
                        with self.assertRaisesRegex(RuntimeError, pattern):
                            seal.seal_and_repackage(self.bundle)
                self.assertEqual(self.commands, [])
                self.assertEqual(self.archive.read_bytes(), b"old archive")
                self.assertEqual(self.dmg.read_bytes(), b"old disk image")

        with self.assertRaisesRegex(RuntimeError, "strict MAJOR.MINOR.PATCH"):
            seal.app_identity(self.macos / seal.APP_NAME, "v0.8.24")

    def test_malformed_or_symlinked_info_plist_fails_closed(self) -> None:
        info = self.macos / seal.APP_NAME / "Contents/Info.plist"
        external_plist = self.root / "external-Info.plist"
        external_plist.write_bytes(plistlib.dumps({
            "CFBundleIdentifier": seal.APP_IDENTIFIER,
            "CFBundleShortVersionString": self.expected_version,
            "CFBundleExecutable": seal.EXECUTABLE_NAME,
        }))

        for label, setup in (
            ("invalid-plist", lambda: info.write_bytes(b"not a plist")),
            ("non-dict-plist", lambda: info.write_bytes(plistlib.dumps([self.expected_version]))),
            ("symlinked-plist", lambda: (info.unlink(), info.symlink_to(external_plist))),
        ):
            with self.subTest(plist_case=label):
                self.commands.clear()
                setup()
                with mock.patch.object(seal, "run", side_effect=self.fake_run):
                    with self.assertRaisesRegex(RuntimeError, "Info.plist is missing or invalid"):
                        seal.seal_and_repackage(self.bundle)
                self.assertEqual(self.commands, [])
                self.assertEqual(self.archive.read_bytes(), b"old archive")
                self.assertEqual(self.dmg.read_bytes(), b"old disk image")

    def test_signing_failure_keeps_existing_package_outputs(self) -> None:
        def fail_sign(command: list[str], *, env=None, timeout=None):
            self.commands.append(command)
            raise subprocess.CalledProcessError(1, command, stderr=b"codesign failed")

        with mock.patch.object(seal, "run", side_effect=fail_sign):
            with self.assertRaises(subprocess.CalledProcessError):
                seal.seal_and_repackage(self.bundle)
        self.assertEqual(self.archive.read_bytes(), b"old archive")
        self.assertEqual(self.dmg.read_bytes(), b"old disk image")

    def test_run_preserves_called_process_error_diagnostics_and_bounds_large_output(self) -> None:
        secret_value = "arc-secret-env-must-never-appear"
        command = [
            sys.executable,
            "-c",
            (
                "import sys; "
                "sys.stdout.buffer.write(b'native stdout line\\n'); "
                "sys.stderr.buffer.write(b'hdiutil: verify failed - \\xffdetail\\n'); "
                "sys.exit(7)"
            ),
        ]
        with self.assertRaises(subprocess.CalledProcessError) as ctx:
            seal.run(command, env={**os.environ, "ARC_TEST_SECRET": secret_value})

        err = ctx.exception
        self.assertIsInstance(err, seal.CommandFailedError)
        self.assertIs(type(err.__cause__), subprocess.CalledProcessError)
        self.assertEqual(err.returncode, 7)
        self.assertEqual(err.cmd, command)
        self.assertEqual(err.stdout, b"native stdout line\n")
        self.assertEqual(err.stderr, b"hdiutil: verify failed - \xffdetail\n")
        rendered = str(err)
        self.assertIn("returned non-zero exit status 7", rendered)
        self.assertIn("native stdout line", rendered)
        self.assertIn("hdiutil: verify failed - \ufffddetail", rendered)
        self.assertNotIn(secret_value, rendered)
        self.assertNotIn("ARC_TEST_SECRET", rendered)

        large_size = seal.DIAGNOSTIC_STREAM_LIMIT_BYTES * 3
        large_command = [
            sys.executable,
            "-c",
            (
                f"import sys; n = {large_size}; "
                "sys.stdout.buffer.write(b'OUT_HEAD\\n' + b'o' * n + b'\\nOUT_TAIL\\n'); "
                "sys.stderr.buffer.write(b'ERR_HEAD\\n' + b'e' * n + b'\\nERR_TAIL\\n'); "
                "sys.exit(1)"
            ),
        ]
        with self.assertRaises(seal.CommandFailedError) as large_ctx:
            seal.run(large_command)

        large_rendered = str(large_ctx.exception)
        self.assertIn("OUT_HEAD", large_rendered)
        self.assertIn("OUT_TAIL", large_rendered)
        self.assertIn("ERR_HEAD", large_rendered)
        self.assertIn("ERR_TAIL", large_rendered)
        self.assertIn("... [truncated ", large_rendered)
        self.assertLess(len(large_rendered), seal.DIAGNOSTIC_STREAM_LIMIT_BYTES * 3)

        silent_command = [sys.executable, "-c", "import sys; sys.exit(3)"]
        with self.assertRaises(seal.CommandFailedError) as silent_ctx:
            seal.run(silent_command)

        silent_rendered = str(silent_ctx.exception)
        self.assertIn("returned non-zero exit status 3", silent_rendered)
        self.assertIn("(no stdout/stderr output)", silent_rendered)

        with self.assertRaises(ValueError):
            seal.format_stream_excerpt(b"abc", limit=1)

    def test_run_preserves_timeout_diagnostics_and_original_cause(self) -> None:
        command = [
            sys.executable,
            "-c",
            (
                "import sys, time; "
                "sys.stdout.write('before timeout stdout\\n'); sys.stdout.flush(); "
                "sys.stderr.write('before timeout stderr\\n'); sys.stderr.flush(); "
                "time.sleep(30)"
            ),
        ]
        with self.assertRaises(subprocess.TimeoutExpired) as ctx:
            seal.run(command, timeout=1)

        err = ctx.exception
        self.assertIsInstance(err, seal.CommandTimedOutError)
        self.assertIs(type(err.__cause__), subprocess.TimeoutExpired)
        self.assertEqual(err.timeout, 1)
        rendered = str(err)
        self.assertIn("timed out after 1 seconds", rendered)
        self.assertIn("before timeout stdout", rendered)
        self.assertIn("before timeout stderr", rendered)

    def test_cleanup_detach_failure_preserves_original_mounted_verification_error(self) -> None:
        real_rmtree = shutil.rmtree
        verify_calls = 0
        detach_calls = 0
        rmtree_busy_calls = 0

        def fail_mounted_verify_and_detach(command: list[str], *, env=None, timeout=None):
            nonlocal verify_calls, detach_calls
            if command[0] == str(seal.CODE_SIGN) and "--verify" in command:
                verify_calls += 1
                if verify_calls == 3:
                    self.commands.append(command)
                    raw = subprocess.CalledProcessError(
                        1,
                        command,
                        stderr=b"mounted codesign mismatch",
                    )
                    raise seal.CommandFailedError(raw) from raw
            if command[0] == str(seal.HDITIL) and command[1] == "detach":
                detach_calls += 1
                self.commands.append(command)
                raw = subprocess.CalledProcessError(
                    16,
                    command,
                    stderr=b"hdiutil: detach failed - Resource busy",
                )
                raise seal.CommandFailedError(raw) from raw
            return self.fake_run(command, env=env, timeout=timeout)

        def busy_mount_rmtree(path, *args, **kwargs):
            nonlocal rmtree_busy_calls
            path_obj = Path(path)
            if (path_obj / "mount").is_dir():
                rmtree_busy_calls += 1
                raise OSError(errno.EBUSY, "Resource busy", str(path_obj / "mount"))
            return real_rmtree(path, *args, **kwargs)

        stderr_capture = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=fail_mounted_verify_and_detach):
            with mock.patch.object(seal.shutil, "rmtree", side_effect=busy_mount_rmtree):
                with contextlib.redirect_stderr(stderr_capture):
                    with self.assertRaises(seal.CommandFailedError) as ctx:
                        seal.seal_and_repackage(self.bundle)

        err = ctx.exception
        self.assertEqual(verify_calls, 3)
        self.assertEqual(err.returncode, 1)
        self.assertIn("--verify", err.cmd)
        self.assertEqual(Path(err.cmd[-1]).parent.name, "mount")
        self.assertIn("mounted codesign mismatch", str(err))
        self.assertEqual(detach_calls, 1)
        self.assertEqual(rmtree_busy_calls, 1)
        if hasattr(err, "add_note"):
            notes = "\n".join(getattr(err, "__notes__", ()))
            self.assertIn("cleanup detach failed", notes)
            self.assertIn("hdiutil: detach failed - Resource busy", notes)
            self.assertIn("cleanup temp dir failed", notes)
            self.assertIn("Resource busy", notes)
        else:
            stderr_text = stderr_capture.getvalue()
            self.assertIn("cleanup detach failed", stderr_text)
            self.assertIn("hdiutil: detach failed - Resource busy", stderr_text)
            self.assertIn("cleanup temp dir failed", stderr_text)
        self.assertEqual(self.archive.read_bytes(), b"old archive")
        self.assertEqual(self.dmg.read_bytes(), b"old disk image")
        self.assertFalse((self.macos / f".{self.archive.name}.sealed.tmp").exists())
        self.assertFalse((self.dmg_dir / f".{self.dmg.stem}.sealed.tmp.dmg").exists())

        self.commands.clear()
        normal_detach_calls = 0
        normal_rmtree_busy_calls = 0

        def fail_normal_detach(command: list[str], *, env=None, timeout=None):
            nonlocal normal_detach_calls
            if command[0] == str(seal.HDITIL) and command[1] == "detach":
                normal_detach_calls += 1
                self.commands.append(command)
                raw = subprocess.CalledProcessError(
                    16,
                    command,
                    stderr=b"hdiutil: detach failed - Resource busy",
                )
                raise seal.CommandFailedError(raw) from raw
            return self.fake_run(command, env=env, timeout=timeout)

        def normal_busy_mount_rmtree(path, *args, **kwargs):
            nonlocal normal_rmtree_busy_calls
            path_obj = Path(path)
            if (path_obj / "mount").is_dir():
                normal_rmtree_busy_calls += 1
                raise OSError(errno.EBUSY, "Resource busy", str(path_obj / "mount"))
            return real_rmtree(path, *args, **kwargs)

        detach_stderr_capture = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=fail_normal_detach):
            with mock.patch.object(seal.shutil, "rmtree", side_effect=normal_busy_mount_rmtree):
                with contextlib.redirect_stderr(detach_stderr_capture):
                    with self.assertRaises(seal.CommandFailedError) as detach_ctx:
                        seal.seal_and_repackage(self.bundle)

        detach_err = detach_ctx.exception
        self.assertEqual(detach_err.returncode, 16)
        self.assertIn("hdiutil: detach failed - Resource busy", str(detach_err))
        self.assertEqual(normal_detach_calls, 1)
        self.assertEqual(normal_rmtree_busy_calls, 1)
        if hasattr(detach_err, "add_note"):
            notes = "\n".join(getattr(detach_err, "__notes__", ()))
            self.assertIn("cleanup temp dir failed", notes)
            self.assertIn("Resource busy", notes)
        else:
            stderr_text = detach_stderr_capture.getvalue()
            self.assertIn("cleanup temp dir failed", stderr_text)
            self.assertIn("Resource busy", stderr_text)
        self.assertEqual(self.archive.read_bytes(), b"old archive")
        self.assertEqual(self.dmg.read_bytes(), b"old disk image")
        self.assertFalse((self.macos / f".{self.archive.name}.sealed.tmp").exists())
        self.assertFalse((self.dmg_dir / f".{self.dmg.stem}.sealed.tmp.dmg").exists())

    def test_cleanup_error_recording_and_temp_dir_clean_exit_fail_closed(self) -> None:
        if hasattr(RuntimeError, "add_note"):
            active = RuntimeError("original failure")
            seal._record_cleanup_error(active, "cleanup detach failed", OSError("busy"))
            self.assertIn("cleanup detach failed: busy", getattr(active, "__notes__", ()))

        class _NoAddNoteError(RuntimeError):
            add_note = None

        fallback_error = _NoAddNoteError("original failure")
        stderr_capture = io.StringIO()
        with contextlib.redirect_stderr(stderr_capture):
            seal._record_cleanup_error(fallback_error, "cleanup detach failed", OSError("busy"))
        self.assertEqual(stderr_capture.getvalue(), "cleanup detach failed: busy\n")

        with mock.patch.object(
            seal.shutil,
            "rmtree",
            side_effect=OSError(errno.EBUSY, "Resource busy"),
        ):
            with self.assertRaises(OSError) as ctx:
                with seal._TempWorkDir(prefix="arc-clean-exit-", parent=self.root) as work:
                    self.assertTrue(work.is_dir())
        self.assertEqual(ctx.exception.errno, errno.EBUSY)

    def test_verify_disk_image_happy_path_has_zero_delay_and_single_attempt(self) -> None:
        dmg_tmp = self.dmg_dir / ".ARC Node.sealed.tmp.dmg"
        dmg_tmp.write_bytes(b"valid disk image bytes")
        clock = _FakeClock()
        recorded: list[tuple[list[str], float | None]] = []

        def fake_verify(command: list[str], *, env=None, timeout=None):
            recorded.append((command, timeout))
            return subprocess.CompletedProcess(command, 0, b"", b"")

        stderr_capture = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=fake_verify):
            with contextlib.redirect_stderr(stderr_capture):
                seal.verify_disk_image(dmg_tmp, monotonic=clock.monotonic, sleep=clock.sleep)

        self.assertEqual(recorded, [([str(seal.HDITIL), "verify", str(dmg_tmp)], seal.SUBPROCESS_TIMEOUT_SECONDS)])
        self.assertEqual(clock.sleeps, [])
        self.assertEqual(stderr_capture.getvalue(), "")

    def test_hdiutil_verify_eagain_recovers_within_bound_and_runs_mounted_verification(self) -> None:
        clock = _FakeClock()
        verify_calls = 0

        def transient_verify_then_pass(command: list[str], *, env=None, timeout=None):
            nonlocal verify_calls
            if command[0] == str(seal.HDITIL) and command[1] == "verify":
                self.commands.append(command)
                verify_calls += 1
                clock.advance(0.25)
                if verify_calls < 3:
                    raise self.make_verify_error(Path(command[2]))
                return subprocess.CompletedProcess(command, 0, b"", b"")
            return self.fake_run(command, env=env, timeout=timeout)

        stdout_capture = io.StringIO()
        stderr_capture = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=transient_verify_then_pass):
            with mock.patch.object(seal.time, "monotonic", side_effect=clock.monotonic):
                with mock.patch.object(seal.time, "sleep", side_effect=clock.sleep):
                    with contextlib.redirect_stdout(stdout_capture), contextlib.redirect_stderr(stderr_capture):
                        receipt = seal.seal_and_repackage(self.bundle)

        self.assertEqual(verify_calls, 3)
        self.assertEqual(clock.sleeps, list(seal.DMG_VERIFY_BACKOFF_SECONDS))
        self.assertEqual(stdout_capture.getvalue(), "")
        recovery_log = stderr_capture.getvalue()
        self.assertIn("attempt 3/3", recovery_log)
        self.assertIn("transient EAGAIN failure(s)", recovery_log)
        self.assertIn("Resource temporarily unavailable", recovery_log)
        self.assertEqual(receipt["executable_sha256"], hashlib.sha256(b"fixture executable").hexdigest())
        self.assertNotEqual(self.archive.read_bytes(), b"old archive")
        self.assertNotEqual(self.dmg.read_bytes(), b"old disk image")
        self.assertFalse((self.macos / f".{self.archive.name}.sealed.tmp").exists())
        self.assertFalse((self.dmg_dir / f".{self.dmg.stem}.sealed.tmp.dmg").exists())

        verify_indices = [
            i for i, cmd in enumerate(self.commands)
            if cmd[0] == str(seal.HDITIL) and cmd[1] == "verify"
        ]
        create_indices = [
            i for i, cmd in enumerate(self.commands)
            if cmd[0] == str(seal.HDITIL) and cmd[1] == "create"
        ]
        attach_indices = [
            i for i, cmd in enumerate(self.commands)
            if cmd[0] == str(seal.HDITIL) and cmd[1] == "attach"
        ]
        detach_indices = [
            i for i, cmd in enumerate(self.commands)
            if cmd[0] == str(seal.HDITIL) and cmd[1] == "detach"
        ]
        mounted_verify_indices = [
            i for i, cmd in enumerate(self.commands)
            if cmd[0] == str(seal.CODE_SIGN) and "--verify" in cmd and Path(cmd[-1]).parent.name == "mount"
        ]
        self.assertEqual(len(create_indices), 1)
        self.assertEqual(len(verify_indices), 3)
        self.assertEqual(len(attach_indices), 1)
        self.assertEqual(len(detach_indices), 1)
        self.assertEqual(len(mounted_verify_indices), 1)
        self.assertLess(create_indices[0], verify_indices[0])
        self.assertLess(verify_indices[-1], attach_indices[0])
        self.assertLess(attach_indices[0], mounted_verify_indices[0])
        self.assertLess(mounted_verify_indices[0], detach_indices[0])

    def test_hdiutil_verify_eagain_exhausted_preserves_diagnostics_and_old_packages(self) -> None:
        clock = _FakeClock()
        verify_calls = 0

        def always_eagain(command: list[str], *, env=None, timeout=None):
            nonlocal verify_calls
            if command[0] == str(seal.HDITIL) and command[1] == "verify":
                self.commands.append(command)
                verify_calls += 1
                raise self.make_verify_error(Path(command[2]))
            return self.fake_run(command, env=env, timeout=timeout)

        stderr_capture = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=always_eagain):
            with mock.patch.object(seal.time, "monotonic", side_effect=clock.monotonic):
                with mock.patch.object(seal.time, "sleep", side_effect=clock.sleep):
                    with contextlib.redirect_stderr(stderr_capture):
                        with self.assertRaises(seal.CommandFailedError) as ctx:
                            seal.seal_and_repackage(self.bundle)

        err = ctx.exception
        self.assertEqual(verify_calls, seal.DMG_VERIFY_MAX_ATTEMPTS)
        self.assertEqual(clock.sleeps, list(seal.DMG_VERIFY_BACKOFF_SECONDS))
        self.assertEqual(err.returncode, 1)
        self.assertIs(type(err.__cause__), subprocess.CalledProcessError)
        self.assertIn("Resource temporarily unavailable", str(err))
        notes = self.diagnostic_notes_text(err, stderr_capture)
        self.assertIn("prior hdiutil verify attempt: attempt 1 exited 1:", notes)
        self.assertIn("prior hdiutil verify attempt: attempt 2 exited 1:", notes)
        self.assertFalse(
            any(cmd[0] == str(seal.HDITIL) and cmd[1] == "attach" for cmd in self.commands)
        )
        self.assertEqual(self.archive.read_bytes(), b"old archive")
        self.assertEqual(self.dmg.read_bytes(), b"old disk image")
        self.assertFalse((self.macos / f".{self.archive.name}.sealed.tmp").exists())
        self.assertFalse((self.dmg_dir / f".{self.dmg.stem}.sealed.tmp.dmg").exists())

    def test_verify_disk_image_never_retries_nonmatching_errors_timeouts_or_other_commands(self) -> None:
        dmg_tmp = self.root / "standalone-verification-input.dmg"
        dmg_tmp.write_bytes(b"valid disk image bytes")
        exact_eagain_stderr = (
            f'hdiutil: verify: unable to recognize "{dmg_tmp}" as a disk image. '
            "(Resource temporarily unavailable)\n"
            "hdiutil: verify failed - Resource temporarily unavailable\n"
        ).encode("utf-8")

        non_retryable_cases: list[tuple[str, BaseException]] = [
            (
                "mixed-checksum-and-eagain",
                self.make_verify_error(
                    dmg_tmp,
                    stderr=b"hdiutil: verify: checksum failed\n" + exact_eagain_stderr,
                ),
            ),
            (
                "mixed-permission-and-eagain",
                self.make_verify_error(
                    dmg_tmp,
                    stderr=b"Permission denied\n" + exact_eagain_stderr,
                ),
            ),
            (
                "corrupted-image",
                self.make_verify_error(
                    dmg_tmp,
                    stderr=b"hdiutil: verify failed - image data corrupted\n",
                ),
            ),
            (
                "unrecognized-not-eagain",
                self.make_verify_error(
                    dmg_tmp,
                    stderr=(
                        f'hdiutil: verify: unable to recognize "{dmg_tmp}" as a disk image. '
                        "(image not recognized)\n"
                        "hdiutil: verify failed - image not recognized\n"
                    ).encode("utf-8"),
                ),
            ),
            (
                "wrong-path-in-stderr",
                self.make_verify_error(
                    dmg_tmp,
                    stderr=(
                        'hdiutil: verify: unable to recognize "/other/image.dmg" as a disk image. '
                        "(Resource temporarily unavailable)\n"
                        "hdiutil: verify failed - Resource temporarily unavailable\n"
                    ).encode("utf-8"),
                ),
            ),
            (
                "nonempty-stdout-with-eagain-stderr",
                self.make_verify_error(
                    dmg_tmp,
                    stdout=b"CRC32 mismatch\n",
                    stderr=exact_eagain_stderr,
                ),
            ),
            (
                "exit-code-2",
                self.make_verify_error(dmg_tmp, returncode=2, stderr=exact_eagain_stderr),
            ),
            (
                "exit-code-16",
                self.make_verify_error(dmg_tmp, returncode=16, stderr=exact_eagain_stderr),
            ),
            (
                "empty-stderr",
                self.make_verify_error(dmg_tmp, stderr=b""),
            ),
            (
                "unrelated-cmd-in-error",
                self.make_verify_error(
                    dmg_tmp,
                    cmd=[str(seal.HDITIL), "attach", str(dmg_tmp)],
                    stderr=exact_eagain_stderr,
                ),
            ),
            (
                "timeout-expired",
                seal.CommandTimedOutError(
                    subprocess.TimeoutExpired(
                        [str(seal.HDITIL), "verify", str(dmg_tmp)],
                        seal.SUBPROCESS_TIMEOUT_SECONDS,
                        stderr=exact_eagain_stderr,
                    )
                ),
            ),
        ]

        for label, injected in non_retryable_cases:
            with self.subTest(case=label):
                clock = _FakeClock()
                calls = 0

                def fail_once(command: list[str], *, env=None, timeout=None):
                    nonlocal calls
                    calls += 1
                    raise injected

                with mock.patch.object(seal, "run", side_effect=fail_once):
                    with self.assertRaises(type(injected)) as ctx:
                        seal.verify_disk_image(dmg_tmp, monotonic=clock.monotonic, sleep=clock.sleep)
                self.assertIs(ctx.exception, injected)
                self.assertEqual(calls, 1)
                self.assertEqual(clock.sleeps, [])

        self.assertEqual(
            list(self.dmg_dir.glob("*.dmg")),
            [self.dmg],
            "standalone verifier fixtures must live outside the release package directory",
        )
        other_command_cases = (
            ("codesign-sign", lambda cmd: cmd[0] == str(seal.CODE_SIGN) and "--sign" in cmd),
            ("tar-create", lambda cmd: cmd[0] == str(seal.TAR) and "-czf" in cmd),
            ("hdiutil-create", lambda cmd: cmd[0] == str(seal.HDITIL) and cmd[1] == "create"),
            ("hdiutil-attach", lambda cmd: cmd[0] == str(seal.HDITIL) and cmd[1] == "attach"),
            ("hdiutil-detach", lambda cmd: cmd[0] == str(seal.HDITIL) and cmd[1] == "detach"),
        )
        for label, matcher in other_command_cases:
            with self.subTest(non_verify_command=label):
                self.commands.clear()
                clock = _FakeClock()
                matched_calls = 0

                def fail_non_verify(command: list[str], *, env=None, timeout=None):
                    nonlocal matched_calls
                    if matcher(command):
                        self.commands.append(command)
                        matched_calls += 1
                        target = Path(command[-1])
                        raise self.make_verify_error(target, cmd=command)
                    return self.fake_run(command, env=env, timeout=timeout)

                with mock.patch.object(seal, "run", side_effect=fail_non_verify):
                    with mock.patch.object(seal.time, "monotonic", side_effect=clock.monotonic):
                        with mock.patch.object(seal.time, "sleep", side_effect=clock.sleep):
                            with self.assertRaises(seal.CommandFailedError):
                                seal.seal_and_repackage(self.bundle)
                self.assertEqual(matched_calls, 1)
                self.assertEqual(clock.sleeps, [])
                self.assertEqual(self.archive.read_bytes(), b"old archive")
                self.assertEqual(self.dmg.read_bytes(), b"old disk image")

    def test_verify_disk_image_rejects_changed_symlinked_empty_or_vanished_image(self) -> None:
        missing = self.dmg_dir / ".missing.sealed.tmp.dmg"
        empty = self.dmg_dir / ".empty.sealed.tmp.dmg"
        empty.write_bytes(b"")
        real_target = self.dmg_dir / ".target.sealed.tmp.dmg"
        real_target.write_bytes(b"real disk image bytes")
        linked = self.dmg_dir / ".linked.sealed.tmp.dmg"
        linked.symlink_to(real_target)

        for label, path, pattern in (
            ("initial-missing", missing, "missing or unreadable"),
            ("initial-empty", empty, "empty"),
            ("initial-symlink", linked, "symlinked"),
        ):
            with self.subTest(initial_case=label):
                clock = _FakeClock()
                calls = 0

                def should_not_run(command: list[str], *, env=None, timeout=None):
                    nonlocal calls
                    calls += 1
                    return subprocess.CompletedProcess(command, 0, b"", b"")

                with mock.patch.object(seal, "run", side_effect=should_not_run):
                    with self.assertRaisesRegex(RuntimeError, pattern):
                        seal.verify_disk_image(path, monotonic=clock.monotonic, sleep=clock.sleep)
                self.assertEqual(calls, 0)
                self.assertEqual(clock.sleeps, [])

        other_file = self.dmg_dir / ".other-valid.dmg"
        other_file.write_bytes(b"alternate disk image")

        def replace_different_size(dmg_path: Path) -> None:
            replacement = self.dmg_dir / ".replacement-diff.dmg"
            replacement.write_bytes(b"replaced disk image with new size")
            os.replace(replacement, dmg_path)

        def replace_same_size(dmg_path: Path) -> None:
            replacement = self.dmg_dir / ".replacement-same.dmg"
            replacement.write_bytes(b"REPLACED DISK IMAGE 12")
            os.replace(replacement, dmg_path)

        mutations: list[tuple[str, Callable[[Path], object], str]] = [
            ("vanished", lambda p: p.unlink(), "missing or unreadable"),
            ("symlinked", lambda p: (p.unlink(), p.symlink_to(other_file)), "symlinked"),
            ("truncated-empty", lambda p: p.write_bytes(b""), "empty"),
            ("replaced-different-size", replace_different_size, "changed identity"),
            ("replaced-same-size", replace_same_size, "changed identity"),
        ]
        for label, mutate, pattern in mutations:
            with self.subTest(retry_mutation=label):
                dmg_tmp = self.dmg_dir / f".{label}.sealed.tmp.dmg"
                dmg_tmp.write_bytes(b"original disk image 12")
                clock = _FakeClock()
                calls = 0

                def fail_first_attempt(command: list[str], *, env=None, timeout=None):
                    nonlocal calls
                    calls += 1
                    raise self.make_verify_error(dmg_tmp)

                def mutate_during_backoff(seconds: float) -> None:
                    clock.sleep(seconds)
                    mutate(dmg_tmp)

                stderr_capture = io.StringIO()
                with mock.patch.object(seal, "run", side_effect=fail_first_attempt):
                    with contextlib.redirect_stderr(stderr_capture):
                        with self.assertRaisesRegex(RuntimeError, pattern) as ctx:
                            seal.verify_disk_image(
                                dmg_tmp,
                                monotonic=clock.monotonic,
                                sleep=mutate_during_backoff,
                            )
                self.assertEqual(calls, 1)
                self.assertEqual(clock.sleeps, [seal.DMG_VERIFY_BACKOFF_SECONDS[0]])
                notes = self.diagnostic_notes_text(ctx.exception, stderr_capture)
                self.assertIn("prior hdiutil verify attempt: attempt 1 exited 1:", notes)

    def test_verify_disk_image_enforces_aggregate_deadline_and_preserves_prior_diagnostics_on_later_fatal(self) -> None:
        dmg_tmp = self.dmg_dir / ".deadline.sealed.tmp.dmg"
        dmg_tmp.write_bytes(b"valid disk image bytes")

        with self.assertRaises(ValueError):
            seal.verify_disk_image(dmg_tmp, max_attempts=0)
        with self.assertRaises(ValueError):
            seal.verify_disk_image(dmg_tmp, timeout=0)
        with self.assertRaises(ValueError):
            seal.verify_disk_image(dmg_tmp, backoff_seconds=(-0.1,))

        clock_a = _FakeClock(start=100.0)
        timeouts_seen: list[float | None] = []

        def shrinking_budget_run(command: list[str], *, env=None, timeout=None):
            timeouts_seen.append(timeout)
            if len(timeouts_seen) == 1:
                clock_a.advance(3.0)
                raise self.make_verify_error(dmg_tmp)
            if len(timeouts_seen) == 2:
                clock_a.advance(2.0)
                raise self.make_verify_error(dmg_tmp)
            clock_a.advance(1.0)
            return subprocess.CompletedProcess(command, 0, b"", b"")

        stderr_a = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=shrinking_budget_run):
            with contextlib.redirect_stderr(stderr_a):
                seal.verify_disk_image(
                    dmg_tmp,
                    timeout=10.0,
                    monotonic=clock_a.monotonic,
                    sleep=clock_a.sleep,
                )
        self.assertEqual(timeouts_seen, [10.0, 6.5, 3.5])
        self.assertEqual(clock_a.sleeps, [0.5, 1.0])

        clock_b = _FakeClock(start=200.0)
        calls_b = 0

        def exhaust_before_backoff(command: list[str], *, env=None, timeout=None):
            nonlocal calls_b
            calls_b += 1
            clock_b.advance(4.7)
            raise self.make_verify_error(dmg_tmp)

        stderr_b = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=exhaust_before_backoff):
            with contextlib.redirect_stderr(stderr_b):
                with self.assertRaises(seal.CommandFailedError) as ctx_b:
                    seal.verify_disk_image(
                        dmg_tmp,
                        timeout=5.0,
                        monotonic=clock_b.monotonic,
                        sleep=clock_b.sleep,
                    )
        self.assertEqual(calls_b, 1)
        self.assertEqual(clock_b.sleeps, [])
        notes_b = self.diagnostic_notes_text(ctx_b.exception, stderr_b)
        self.assertIn("aggregate verify deadline (5s) exhausted before attempt 2", notes_b)

        clock_c = _FakeClock(start=300.0)
        calls_c = 0

        def slow_wake_sleep(seconds: float) -> None:
            clock_c.sleeps.append(seconds)
            clock_c.advance(2.0)

        def fail_once_fast(command: list[str], *, env=None, timeout=None):
            nonlocal calls_c
            calls_c += 1
            clock_c.advance(0.5)
            raise self.make_verify_error(dmg_tmp)

        stderr_c = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=fail_once_fast):
            with contextlib.redirect_stderr(stderr_c):
                with self.assertRaises(seal.CommandTimedOutError) as ctx_c:
                    seal.verify_disk_image(
                        dmg_tmp,
                        timeout=2.0,
                        monotonic=clock_c.monotonic,
                        sleep=slow_wake_sleep,
                    )
        self.assertEqual(calls_c, 1)
        self.assertEqual(clock_c.sleeps, [0.5])
        self.assertIs(type(ctx_c.exception.__cause__), subprocess.TimeoutExpired)
        notes_c = self.diagnostic_notes_text(ctx_c.exception, stderr_c)
        self.assertIn("prior hdiutil verify attempt: attempt 1 exited 1:", notes_c)

        clock_d = _FakeClock(start=400.0)
        calls_d = 0

        def eagain_then_checksum_failure(command: list[str], *, env=None, timeout=None):
            nonlocal calls_d
            calls_d += 1
            if calls_d == 1:
                raise self.make_verify_error(dmg_tmp)
            raise self.make_verify_error(
                dmg_tmp,
                stderr=b"hdiutil: verify failed - image data corrupted\n",
            )

        stderr_d = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=eagain_then_checksum_failure):
            with contextlib.redirect_stderr(stderr_d):
                with self.assertRaises(seal.CommandFailedError) as ctx_d:
                    seal.verify_disk_image(dmg_tmp, monotonic=clock_d.monotonic, sleep=clock_d.sleep)
        self.assertEqual(calls_d, 2)
        self.assertEqual(clock_d.sleeps, [0.5])
        self.assertIn("image data corrupted", str(ctx_d.exception))
        notes_d = self.diagnostic_notes_text(ctx_d.exception, stderr_d)
        self.assertIn("prior hdiutil verify attempt: attempt 1 exited 1:", notes_d)
        self.assertIn("Resource temporarily unavailable", notes_d)

        clock_e = _FakeClock(start=500.0)
        calls_e = 0

        def eagain_then_timeout(command: list[str], *, env=None, timeout=None):
            nonlocal calls_e
            calls_e += 1
            if calls_e == 1:
                raise self.make_verify_error(dmg_tmp)
            raw = subprocess.TimeoutExpired(command, timeout or 1.0, stderr=b"verify hung\n")
            err = seal.CommandTimedOutError(raw)
            err.__cause__ = raw
            raise err from raw

        stderr_e = io.StringIO()
        with mock.patch.object(seal, "run", side_effect=eagain_then_timeout):
            with contextlib.redirect_stderr(stderr_e):
                with self.assertRaises(seal.CommandTimedOutError) as ctx_e:
                    seal.verify_disk_image(dmg_tmp, monotonic=clock_e.monotonic, sleep=clock_e.sleep)
        self.assertEqual(calls_e, 2)
        self.assertEqual(clock_e.sleeps, [0.5])
        self.assertIs(type(ctx_e.exception.__cause__), subprocess.TimeoutExpired)
        self.assertIn("verify hung", str(ctx_e.exception))
        notes_e = self.diagnostic_notes_text(ctx_e.exception, stderr_e)
        self.assertIn("prior hdiutil verify attempt: attempt 1 exited 1:", notes_e)

    @unittest.skipUnless(sys.platform == "darwin", "requires native macOS codesign and hdiutil")
    def test_native_codesign_archive_and_dmg_round_trip(self) -> None:
        if not all(Path(tool).is_file() for tool in ("/usr/bin/codesign", "/usr/bin/hdiutil", "/usr/bin/tar")):
            self.skipTest("native macOS packaging tools are unavailable")
        executable = self.macos / seal.APP_NAME / "Contents/MacOS/arc-desktop"
        shutil.copyfile("/usr/bin/true", executable)
        executable.chmod(0o755)
        seal.CODE_SIGN = Path("/usr/bin/codesign")
        seal.HDITIL = Path("/usr/bin/hdiutil")
        seal.TAR = Path("/usr/bin/tar")

        receipt = seal.seal_and_repackage(self.bundle)

        self.assertTrue(receipt["executable_sha256"])
        self.assertGreater(self.archive.stat().st_size, len(b"old archive"))
        self.assertGreater(self.dmg.stat().st_size, len(b"old disk image"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
