#!/usr/bin/env python3
"""Ad-hoc seal a Tauri macOS app, then rebuild and verify its archive and DMG.

This creates an app-bundle code seal only. It does not provide Developer ID
signing or notarization, and intentionally uses no signing secrets.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable
import hashlib
import json
import math
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time


REPO_ROOT = Path(__file__).resolve().parents[2]
TAURI_CONFIG_RELATIVE = Path("desktop") / "src-tauri" / "tauri.conf.json"
APP_NAME = "ARC Node.app"
APP_IDENTIFIER = "network.arc.desktop"
EXECUTABLE_NAME = "arc-desktop"
VERSION_RE = re.compile(r"\A(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\Z")
CODE_SIGN = Path("/usr/bin/codesign")
HDITIL = Path("/usr/bin/hdiutil")
TAR = Path("/usr/bin/tar")
SUBPROCESS_TIMEOUT_SECONDS = 180
DIAGNOSTIC_STREAM_LIMIT_BYTES = 4096
DMG_VERIFY_MAX_ATTEMPTS = 3
DMG_VERIFY_BACKOFF_SECONDS = (0.5, 1.0)
DMG_VERIFY_PRIOR_EXCERPT_LIMIT_BYTES = 512


def format_stream_excerpt(
    raw: bytes | str | None,
    *,
    limit: int = DIAGNOSTIC_STREAM_LIMIT_BYTES,
) -> str | None:
    if limit < 2:
        raise ValueError("diagnostic stream limit must be at least 2 bytes")
    if raw is None:
        return None
    data = raw.encode("utf-8", errors="replace") if isinstance(raw, str) else bytes(raw)
    trimmed = data.strip()
    if not trimmed:
        return None
    if len(trimmed) <= limit:
        return trimmed.decode("utf-8", errors="replace")
    head_len = limit // 2
    tail_len = limit - head_len
    omitted = len(trimmed) - limit
    head = trimmed[:head_len].decode("utf-8", errors="replace").rstrip()
    tail = trimmed[-tail_len:].decode("utf-8", errors="replace").lstrip()
    return f"{head}\n... [truncated {omitted} of {len(trimmed)} bytes] ...\n{tail}"


def format_subprocess_failure(
    summary: str,
    stdout: bytes | str | None,
    stderr: bytes | str | None,
    *,
    limit: int = DIAGNOSTIC_STREAM_LIMIT_BYTES,
) -> str:
    parts = [summary]
    stdout_excerpt = format_stream_excerpt(stdout, limit=limit)
    stderr_excerpt = format_stream_excerpt(stderr, limit=limit)
    if stdout_excerpt is not None:
        parts.append(f"stdout:\n{stdout_excerpt}")
    if stderr_excerpt is not None:
        parts.append(f"stderr:\n{stderr_excerpt}")
    if stdout_excerpt is None and stderr_excerpt is None:
        parts.append("(no stdout/stderr output)")
    return "\n".join(parts)


class CommandFailedError(subprocess.CalledProcessError):
    def __init__(self, error: subprocess.CalledProcessError) -> None:
        super().__init__(
            error.returncode,
            error.cmd,
            output=error.output,
            stderr=error.stderr,
        )

    def __str__(self) -> str:
        return format_subprocess_failure(super().__str__(), self.stdout, self.stderr)


class CommandTimedOutError(subprocess.TimeoutExpired):
    def __init__(self, error: subprocess.TimeoutExpired) -> None:
        super().__init__(
            error.cmd,
            error.timeout,
            output=error.output,
            stderr=error.stderr,
        )

    def __str__(self) -> str:
        return format_subprocess_failure(super().__str__(), self.stdout, self.stderr)


def _record_diagnostic_note(
    active_error: BaseException,
    label: str,
    detail: str,
) -> None:
    note = f"{label}: {detail}"
    add_note = getattr(active_error, "add_note", None)
    if callable(add_note):
        add_note(note)
    else:
        sys.stderr.write(f"{note}\n")


def _record_cleanup_error(
    active_error: BaseException,
    label: str,
    cleanup_error: BaseException,
) -> None:
    _record_diagnostic_note(active_error, label, str(cleanup_error))


class _TempWorkDir:
    def __init__(self, *, prefix: str, parent: Path) -> None:
        self._prefix = prefix
        self._parent = parent
        self._path: Path | None = None

    def __enter__(self) -> Path:
        self._path = Path(tempfile.mkdtemp(prefix=self._prefix, dir=self._parent))
        return self._path

    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        _traceback: object,
    ) -> None:
        if self._path is None:
            return
        try:
            shutil.rmtree(self._path)
        except OSError as cleanup_error:
            if exc_value is None:
                raise
            _record_cleanup_error(exc_value, "cleanup temp dir failed", cleanup_error)


class _MountedDiskImage:
    def __init__(self, dmg_path: Path, mount_point: Path) -> None:
        self._dmg_path = dmg_path
        self._mount_point = mount_point

    def __enter__(self) -> Path:
        run([
            str(HDITIL), "attach", "-readonly", "-nobrowse", "-noautoopen",
            "-mountpoint", str(self._mount_point), str(self._dmg_path),
        ])
        return self._mount_point

    def __exit__(
        self,
        _exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        _traceback: object,
    ) -> None:
        try:
            run([str(HDITIL), "detach", str(self._mount_point), "-quiet"])
        except (subprocess.SubprocessError, OSError) as cleanup_error:
            if exc_value is None:
                raise
            _record_cleanup_error(exc_value, "cleanup detach failed", cleanup_error)


def run(
    command: list[str],
    *,
    env: dict[str, str] | None = None,
    timeout: float = SUBPROCESS_TIMEOUT_SECONDS,
) -> subprocess.CompletedProcess[bytes]:
    try:
        return subprocess.run(
            command,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout,
            env=env,
        )
    except subprocess.CalledProcessError as error:
        raise CommandFailedError(error) from error
    except subprocess.TimeoutExpired as error:
        raise CommandTimedOutError(error) from error


def _decode_stream_text(raw: bytes | str | None) -> str:
    if raw is None:
        return ""
    if isinstance(raw, str):
        return raw
    return bytes(raw).decode("utf-8", errors="replace")


def _disk_image_identity(dmg_path: Path) -> tuple[int, int, int, int]:
    try:
        info = os.lstat(dmg_path)
    except OSError as error:
        raise RuntimeError(f"disk image {dmg_path} is missing or unreadable") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise RuntimeError(f"disk image {dmg_path} is symlinked or not a regular file")
    if info.st_size <= 0:
        raise RuntimeError(f"disk image {dmg_path} is empty")
    return (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)


def _is_transient_hdiutil_verify_eagain(
    error: subprocess.CalledProcessError,
    dmg_path: Path,
) -> bool:
    if error.returncode != 1:
        return False
    expected_command = [str(HDITIL), "verify", str(dmg_path)]
    if not isinstance(error.cmd, (list, tuple)) or list(error.cmd) != expected_command:
        return False
    if _decode_stream_text(error.stdout).strip():
        return False
    stderr_lines = [
        line.strip()
        for line in _decode_stream_text(error.stderr).splitlines()
        if line.strip()
    ]
    expected_lines = [
        (
            f'hdiutil: verify: unable to recognize "{dmg_path}" as a disk image. '
            "(Resource temporarily unavailable)"
        ),
        "hdiutil: verify failed - Resource temporarily unavailable",
    ]
    return stderr_lines == expected_lines


def _format_prior_verify_attempt(
    attempt: int,
    error: subprocess.CalledProcessError,
) -> str:
    stderr_excerpt = (
        format_stream_excerpt(error.stderr, limit=DMG_VERIFY_PRIOR_EXCERPT_LIMIT_BYTES)
        or "(no stderr output)"
    )
    summary = f"attempt {attempt} exited {error.returncode}: {stderr_excerpt}"
    return format_stream_excerpt(summary, limit=DIAGNOSTIC_STREAM_LIMIT_BYTES) or summary


def _attach_prior_verify_notes(error: BaseException, prior_attempts: list[str]) -> None:
    for summary in prior_attempts:
        _record_diagnostic_note(error, "prior hdiutil verify attempt", summary)


def verify_disk_image(
    dmg_path: Path,
    *,
    max_attempts: int = DMG_VERIFY_MAX_ATTEMPTS,
    backoff_seconds: tuple[float, ...] = DMG_VERIFY_BACKOFF_SECONDS,
    timeout: float = SUBPROCESS_TIMEOUT_SECONDS,
    monotonic: Callable[[], float] | None = None,
    sleep: Callable[[float], None] | None = None,
) -> None:
    if max_attempts < 1:
        raise ValueError("max_attempts must be at least 1")
    if not math.isfinite(timeout) or timeout <= 0:
        raise ValueError("timeout must be a finite positive number")
    if any(not math.isfinite(delay) or delay < 0 for delay in backoff_seconds):
        raise ValueError("backoff_seconds must be finite non-negative numbers")

    clock = time.monotonic if monotonic is None else monotonic
    sleeper = time.sleep if sleep is None else sleep
    command = [str(HDITIL), "verify", str(dmg_path)]
    expected_identity = _disk_image_identity(dmg_path)
    deadline = clock() + timeout
    prior_attempts: list[str] = []

    for attempt in range(1, max_attempts + 1):
        if attempt > 1:
            try:
                current_identity = _disk_image_identity(dmg_path)
            except RuntimeError as identity_error:
                _attach_prior_verify_notes(identity_error, prior_attempts)
                raise
            if current_identity != expected_identity:
                identity_error = RuntimeError(
                    f"disk image {dmg_path} changed identity before retry attempt {attempt}"
                )
                _attach_prior_verify_notes(identity_error, prior_attempts)
                raise identity_error

        remaining = deadline - clock()
        if remaining <= 0:
            raw_timeout = subprocess.TimeoutExpired(command, timeout)
            timeout_error = CommandTimedOutError(raw_timeout)
            _attach_prior_verify_notes(timeout_error, prior_attempts)
            raise timeout_error from raw_timeout

        try:
            run(command, timeout=remaining)
        except subprocess.CalledProcessError as error:
            if not _is_transient_hdiutil_verify_eagain(error, dmg_path):
                _attach_prior_verify_notes(error, prior_attempts)
                raise
            attempt_summary = _format_prior_verify_attempt(attempt, error)
            if attempt >= max_attempts:
                _attach_prior_verify_notes(error, prior_attempts)
                raise
            delay = (
                backoff_seconds[min(attempt - 1, len(backoff_seconds) - 1)]
                if backoff_seconds
                else 0.0
            )
            remaining_after_failure = deadline - clock()
            if remaining_after_failure <= delay:
                _attach_prior_verify_notes(error, prior_attempts)
                _record_diagnostic_note(
                    error,
                    "hdiutil verify retry aborted",
                    f"aggregate verify deadline ({timeout:g}s) exhausted before attempt {attempt + 1}",
                )
                raise
            prior_attempts.append(attempt_summary)
            if delay > 0:
                sleeper(delay)
        except (subprocess.SubprocessError, OSError, RuntimeError) as error:
            _attach_prior_verify_notes(error, prior_attempts)
            raise
        else:
            if attempt > 1:
                warning = format_stream_excerpt(
                    f"hdiutil verify succeeded on attempt {attempt}/{max_attempts} for "
                    f"{dmg_path.name} after {len(prior_attempts)} transient EAGAIN failure(s): "
                    + "; ".join(prior_attempts),
                    limit=DIAGNOSTIC_STREAM_LIMIT_BYTES,
                )
                if warning is not None:
                    sys.stderr.write(f"{warning}\n")
            return


def one_match(directory: Path, pattern: str, description: str) -> Path:
    matches = sorted(directory.glob(pattern))
    if len(matches) != 1 or matches[0].is_symlink() or not matches[0].is_file():
        raise RuntimeError(f"expected exactly one {description}; found {len(matches)}")
    return matches[0]


def expected_app_version(repo_root: Path | None = None) -> str:
    base_root = REPO_ROOT if repo_root is None else repo_root
    try:
        resolved_root = base_root.resolve(strict=True)
    except OSError as error:
        raise RuntimeError("repository root for desktop Tauri config is invalid") from error
    if not resolved_root.is_dir():
        raise RuntimeError("repository root for desktop Tauri config is invalid")
    config_path = resolved_root / TAURI_CONFIG_RELATIVE
    if config_path.is_symlink() or not config_path.is_file():
        raise RuntimeError("desktop Tauri config is missing or symlinked")
    try:
        resolved_config = config_path.resolve(strict=True)
    except OSError as error:
        raise RuntimeError("desktop Tauri config is unreadable") from error
    if resolved_config != config_path or not resolved_config.is_relative_to(resolved_root):
        raise RuntimeError("desktop Tauri config escapes repository boundary")
    try:
        document = json.loads(resolved_config.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise RuntimeError("desktop Tauri config is missing or invalid JSON") from error
    if not isinstance(document, dict):
        raise RuntimeError("desktop Tauri config must be a JSON object")
    product_name = document.get("productName")
    identifier = document.get("identifier")
    version = document.get("version")
    if (not isinstance(product_name, str)
            or f"{product_name}.app" != APP_NAME
            or not isinstance(identifier, str)
            or identifier != APP_IDENTIFIER):
        raise RuntimeError("desktop Tauri config identity does not match release pins")
    if not isinstance(version, str) or VERSION_RE.fullmatch(version) is None:
        raise RuntimeError("desktop Tauri config version must be strict MAJOR.MINOR.PATCH")
    return version


def app_identity(app: Path, expected_version: str | None = None) -> Path:
    version = expected_app_version() if expected_version is None else expected_version
    if not isinstance(version, str) or VERSION_RE.fullmatch(version) is None:
        raise RuntimeError("expected macOS app version must be strict MAJOR.MINOR.PATCH")
    if app.is_symlink() or not app.is_dir() or app.name != APP_NAME:
        raise RuntimeError("unexpected macOS app bundle path")
    info = app / "Contents" / "Info.plist"
    if info.is_symlink() or not info.is_file():
        raise RuntimeError("macOS app Info.plist is missing or invalid")
    try:
        document = plistlib.loads(info.read_bytes())
    except (OSError, ValueError, plistlib.InvalidFileException) as error:
        raise RuntimeError("macOS app Info.plist is missing or invalid") from error
    if not isinstance(document, dict):
        raise RuntimeError("macOS app Info.plist is missing or invalid")
    if (document.get("CFBundleIdentifier") != APP_IDENTIFIER
            or document.get("CFBundleShortVersionString") != version
            or document.get("CFBundleExecutable") != EXECUTABLE_NAME):
        raise RuntimeError("macOS app identity/version/executable does not match release pins")
    executable = app / "Contents" / "MacOS" / EXECUTABLE_NAME
    if executable.is_symlink() or not executable.is_file() or not os.access(executable, os.X_OK):
        raise RuntimeError("macOS app executable is missing or not executable")
    return executable


def verify_app(app: Path, expected_version: str | None = None) -> str:
    executable = app_identity(app, expected_version)
    run([str(CODE_SIGN), "--verify", "--deep", "--strict", "--verbose=2", str(app)])
    return hashlib.sha256(executable.read_bytes()).hexdigest()


def seal_and_repackage(bundle_root: Path) -> dict[str, str]:
    expected_version = expected_app_version()
    bundle_root = bundle_root.resolve(strict=True)
    app_dir = bundle_root / "macos"
    dmg_dir = bundle_root / "dmg"
    if (not app_dir.is_dir() or app_dir.is_symlink()
            or not dmg_dir.is_dir() or dmg_dir.is_symlink()):
        raise RuntimeError("Tauri macOS bundle directories are missing or symlinked")
    apps = sorted(app_dir.glob("*.app"))
    if len(apps) != 1:
        raise RuntimeError(f"expected one Tauri app bundle; found {len(apps)}")
    app = apps[0]
    app_identity(app, expected_version)
    if not CODE_SIGN.is_file() or not HDITIL.is_file() or not TAR.is_file():
        raise RuntimeError("required macOS packaging tool is missing")
    archive = one_match(app_dir, "*.app.tar.gz", "app updater archive")
    dmg = one_match(dmg_dir, "*.dmg", "disk image")

    run([str(CODE_SIGN), "--force", "--deep", "--sign", "-", str(app)])
    source_hash = verify_app(app, expected_version)

    with _TempWorkDir(prefix="arc-sealed-macos-", parent=bundle_root) as work:
        archive_tmp = app_dir / f".{archive.name}.sealed.tmp"
        dmg_tmp = dmg_dir / f".{dmg.stem}.sealed.tmp.dmg"
        stage = work / "dmg-root"
        stage.mkdir()
        shutil.copytree(app, stage / APP_NAME, symlinks=True)
        (stage / "Applications").symlink_to("/Applications")
        mount = work / "mount"
        mount.mkdir()
        try:
            run([str(TAR), "-czf", str(archive_tmp), "-C", str(app_dir), APP_NAME],
                env={**os.environ, "COPYFILE_DISABLE": "1"})
            with _TempWorkDir(prefix="arc-app-archive-", parent=work) as extracted_root:
                run([str(TAR), "-xzf", str(archive_tmp), "-C", str(extracted_root)],
                    env={**os.environ, "COPYFILE_DISABLE": "1"})
                archived_app = extracted_root / APP_NAME
                if verify_app(archived_app, expected_version) != source_hash:
                    raise RuntimeError("updater archive app differs from sealed source app")

            run([str(HDITIL), "create", "-ov", "-format", "UDZO", "-volname", "ARC Node",
                 "-srcfolder", str(stage), str(dmg_tmp)])
            verify_disk_image(dmg_tmp)
            with _MountedDiskImage(dmg_tmp, mount):
                mounted_apps = sorted(mount.glob("*.app"))
                if len(mounted_apps) != 1:
                    raise RuntimeError(f"rebuilt DMG must contain exactly one app; found {len(mounted_apps)}")
                if verify_app(mounted_apps[0], expected_version) != source_hash:
                    raise RuntimeError("DMG app differs from sealed source app")
            os.replace(archive_tmp, archive)
            os.replace(dmg_tmp, dmg)
        finally:
            archive_tmp.unlink(missing_ok=True)
            dmg_tmp.unlink(missing_ok=True)

    with _TempWorkDir(prefix="arc-final-app-", parent=bundle_root) as root:
        run([str(TAR), "-xzf", str(archive), "-C", str(root)],
            env={**os.environ, "COPYFILE_DISABLE": "1"})
        if verify_app(root / APP_NAME, expected_version) != source_hash:
            raise RuntimeError("final updater archive failed strict bundle verification")
    return {"app": str(app), "archive": str(archive), "dmg": str(dmg),
            "executable_sha256": source_hash}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle-root", type=Path, required=True,
                        help="Tauri target/<rust-target>/release/bundle directory")
    args = parser.parse_args()
    result = seal_and_repackage(args.bundle_root)
    print("ad-hoc sealed app and rebuilt verified macOS packages:", result)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
