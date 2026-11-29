#!/usr/bin/env bash
set -uo pipefail

TEST_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH='' cd -- "$TEST_DIR/../.." && pwd)"
# shellcheck source=/dev/null
. "$TEST_DIR/helpers/testlib.sh"

BACKPORT_VALIDATOR="$REPO_ROOT/scripts/ci/curve25519_backport.py"
RELEASE_TEST_RUNNER="$TEST_DIR/run.sh"
CARGO_DENY_RUNNER="$REPO_ROOT/scripts/ci/run-cargo-deny.sh"

live_curve25519_backport_and_ci_wiring_are_exact() {
    python3 - "$REPO_ROOT" "$BACKPORT_VALIDATOR" "$RELEASE_TEST_RUNNER" "$CARGO_DENY_RUNNER" <<'PY'
import pathlib
import subprocess
import sys

repo_root, validator, release_runner_path, deny_runner_path = map(pathlib.Path, sys.argv[1:])
expected_ok = (
    "curve25519_backport: OK (curve25519-dalek 4.1.3, "
    "canonical_tree=4743e7c6445e, patched_tree=02bfb993eff9)"
)

for label, argv in (
    ("default repo root", [sys.executable, str(validator)]),
    ("explicit repo root", [sys.executable, str(validator), str(repo_root)]),
):
    result = subprocess.run(
        argv,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    if result.returncode != 0 or result.stdout.strip() != expected_ok:
        raise SystemExit(f"curve25519_backport.py ({label}) failed: {result.stdout!r}")

release_runner = release_runner_path.read_text()
entry = '"$TEST_DIR/curve25519_backport_contract_test.sh"'
if release_runner.count(entry) != 1:
    raise SystemExit("release runner must invoke curve25519_backport_contract_test.sh exactly once")

deny_runner = deny_runner_path.read_text()
for required in (
    'SHADOW_HELPER="$SCRIPT_DIR/vendored-advisory-shadow.py"',
    'SHADOW_PROFILE=root',
    'SHADOW_PROFILE=desktop',
    'python3 "$SHADOW_HELPER" rewrite-metadata',
    'python3 "$SHADOW_HELPER" write-policy',
    'python3 "$SHADOW_HELPER" verify-report',
):
    if deny_runner.count(required) != 1:
        raise SystemExit(f"cargo-deny runner missing shadow wiring: {required}")
if "--allow" in deny_runner or " -A " in deny_runner:
    raise SystemExit("cargo-deny runner must not broadly allow advisory findings")
PY
}

source_and_provenance_mutations_fail_closed() {
    python3 - "$REPO_ROOT" "$BACKPORT_VALIDATOR" <<'PY'
import pathlib
import shutil
import subprocess
import sys
import tempfile

repo_root, validator = map(pathlib.Path, sys.argv[1:])
vendor_rel = pathlib.Path("vendor/third_party/curve25519-dalek-4.1.3")
copied_files = (
    "Cargo.toml",
    "Cargo.lock",
    "desktop/src-tauri/Cargo.toml",
    "desktop/src-tauri/Cargo.lock",
    ".gitattributes",
    "deny.toml",
)


def make_copy(base_dir: pathlib.Path, name: str) -> pathlib.Path:
    dest = base_dir / name
    for relative in copied_files:
        target = dest / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(repo_root / relative, target)
    shutil.copytree(repo_root / vendor_rel, dest / vendor_rel, symlinks=True)
    return dest


def run_validator(target_root: pathlib.Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(validator), str(target_root)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


def require_rejected(
    base_dir: pathlib.Path,
    case_name: str,
    mutator,
    expected_message: str,
) -> None:
    candidate = make_copy(base_dir, case_name)
    mutator(candidate)
    result = run_validator(candidate)
    if result.returncode == 0 or expected_message not in result.stdout:
        raise SystemExit(
            f"{case_name} did not fail closed with {expected_message!r}: {result.stdout!r}"
        )


def replace_once(path: pathlib.Path, old: bytes, new: bytes) -> None:
    original = path.read_bytes()
    if original.count(old) != 1:
        raise SystemExit(f"expected single occurrence of {old!r} in {path}")
    path.write_bytes(original.replace(old, new, 1))


with tempfile.TemporaryDirectory(prefix="arc-curve25519-source-mutations.") as temporary:
    base = pathlib.Path(temporary)
    baseline = make_copy(base, "baseline")
    ok = run_validator(baseline)
    if ok.returncode != 0:
        raise SystemExit(f"baseline disposable copy failed: {ok.stdout}")

    require_rejected(
        base,
        "rollback_lo_constant",
        lambda root: replace_once(
            root / vendor_rel / "src/backend/vector/ifma/field.rs",
            b"        let lo = u64x4::splat(72057594037927328u64);\n",
            b"        let lo = u64x4::splat(36028797018963664u64);\n",
        ),
        "vulnerable 16p constant remains",
    )

    require_rejected(
        base,
        "rollback_hi_constant",
        lambda root: replace_once(
            root / vendor_rel / "src/backend/vector/ifma/field.rs",
            b"        let hi = u64x4::splat(72057594037927904u64);\n",
            b"        let hi = u64x4::splat(36028797018963952u64);\n",
        ),
        "vulnerable 16p constant remains",
    )

    require_rejected(
        base,
        "corrupt_lo_constant",
        lambda root: replace_once(
            root / vendor_rel / "src/backend/vector/ifma/field.rs",
            b"        let lo = u64x4::splat(72057594037927328u64);\n",
            b"        let lo = u64x4::splat(72057594037927329u64);\n",
        ),
        "missing exact IFMA negate_lazy 32p lo constant",
    )

    require_rejected(
        base,
        "rollback_edwards_diagram",
        lambda root: replace_once(
            root / vendor_rel / "src/backend/vector/ifma/edwards.rs",
            b"        //    + |    |32p |32p |32p |\n",
            b"        //    + |    |16p |16p |16p |\n",
        ),
        "stale 16p Edwards diagram remains",
    )

    require_rejected(
        base,
        "extra_edit_in_field_rs",
        lambda root: (root / vendor_rel / "src/backend/vector/ifma/field.rs").write_bytes(
            (root / vendor_rel / "src/backend/vector/ifma/field.rs").read_bytes() + b"\n"
        ),
        "patched src/backend/vector/ifma/field.rs SHA-256 drifted",
    )

    require_rejected(
        base,
        "crlf_in_field_rs",
        lambda root: (root / vendor_rel / "src/backend/vector/ifma/field.rs").write_bytes(
            (root / vendor_rel / "src/backend/vector/ifma/field.rs")
            .read_bytes()
            .replace(b"\n", b"\r\n")
        ),
        "missing exact IFMA negate_lazy 32p lo constant",
    )

    require_rejected(
        base,
        "tamper_unrelated_scalar_rs",
        lambda root: (root / vendor_rel / "src/scalar.rs").write_bytes(
            (root / vendor_rel / "src/scalar.rs").read_bytes() + b"\n"
        ),
        "files drifted from canonical 4.1.3 archive",
    )

    require_rejected(
        base,
        "tamper_crate_cargo_toml",
        lambda root: (root / vendor_rel / "Cargo.toml").write_bytes(
            (root / vendor_rel / "Cargo.toml").read_bytes() + b"\n"
        ),
        "Cargo.toml SHA-256 drifted",
    )

    require_rejected(
        base,
        "tamper_license",
        lambda root: (root / vendor_rel / "LICENSE").write_bytes(
            (root / vendor_rel / "LICENSE").read_bytes() + b"\n"
        ),
        "LICENSE SHA-256 drifted",
    )

    require_rejected(
        base,
        "tamper_vcs_info",
        lambda root: replace_once(
            root / vendor_rel / ".cargo_vcs_info.json",
            b"5312a0311ec40df95be953eacfa8a11b9a34bc54",
            b"0000000000000000000000000000000000000000",
        ),
        ".cargo_vcs_info.json drifted",
    )

    require_rejected(
        base,
        "tamper_provenance",
        lambda root: (root / vendor_rel / "ARC-PROVENANCE.md").write_bytes(
            (root / vendor_rel / "ARC-PROVENANCE.md").read_bytes() + b"\n"
        ),
        "ARC-PROVENANCE.md SHA-256 drifted",
    )
PY
}

vendor_tree_structure_and_symlink_mutations_fail_closed() {
    python3 - "$REPO_ROOT" "$BACKPORT_VALIDATOR" <<'PY'
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

repo_root, validator = map(pathlib.Path, sys.argv[1:])
vendor_rel = pathlib.Path("vendor/third_party/curve25519-dalek-4.1.3")
copied_files = (
    "Cargo.toml",
    "Cargo.lock",
    "desktop/src-tauri/Cargo.toml",
    "desktop/src-tauri/Cargo.lock",
    ".gitattributes",
    "deny.toml",
)


def make_copy(base_dir: pathlib.Path, name: str) -> pathlib.Path:
    dest = base_dir / name
    for relative in copied_files:
        target = dest / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(repo_root / relative, target)
    shutil.copytree(repo_root / vendor_rel, dest / vendor_rel, symlinks=True)
    return dest


def run_validator(target_root: pathlib.Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(validator), str(target_root)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


def require_rejected(
    base_dir: pathlib.Path,
    case_name: str,
    mutator,
    expected_message: str,
) -> None:
    candidate = make_copy(base_dir, case_name)
    mutator(candidate)
    result = run_validator(candidate)
    if result.returncode == 0 or expected_message not in result.stdout:
        raise SystemExit(
            f"{case_name} did not fail closed with {expected_message!r}: {result.stdout!r}"
        )


def replace_with_file_symlink(root: pathlib.Path) -> None:
    target = root / vendor_rel / "README.md"
    moved = root / "README.external.md"
    shutil.move(target, moved)
    os.symlink(moved, target)


def replace_with_dir_symlink(root: pathlib.Path) -> None:
    target = root / vendor_rel / "src/backend/vector/ifma"
    moved = root / "ifma-external"
    shutil.move(target, moved)
    os.symlink(moved, target)


def replace_vendor_root_with_symlink(root: pathlib.Path) -> None:
    target = root / vendor_rel
    moved = root / "curve25519-external"
    shutil.move(target, moved)
    os.symlink(moved, target)


with tempfile.TemporaryDirectory(prefix="arc-curve25519-tree-mutations.") as temporary:
    base = pathlib.Path(temporary)
    baseline = make_copy(base, "baseline")
    ok = run_validator(baseline)
    if ok.returncode != 0:
        raise SystemExit(f"baseline disposable copy failed: {ok.stdout}")

    require_rejected(
        base,
        "missing_archive_member",
        lambda root: (root / vendor_rel / "vendor/ristretto.sage").unlink(),
        "archive-member set drifted",
    )

    require_rejected(
        base,
        "extra_file_in_vendor_tree",
        lambda root: (root / vendor_rel / "EXTRA.txt").write_text("unexpected\n"),
        "archive-member set drifted",
    )

    require_rejected(
        base,
        "extra_arc_provenance_file",
        lambda root: (root / vendor_rel / "ARC-EXTRA.md").write_text("unexpected\n"),
        "must contain exactly one ARC provenance file",
    )

    require_rejected(
        base,
        "stray_empty_directory",
        lambda root: (root / vendor_rel / "src/stray_dir").mkdir(),
        "directory layout drifted",
    )

    require_rejected(
        base,
        "symlinked_file_inside_vendor_tree",
        replace_with_file_symlink,
        "symlinked or non-regular file",
    )

    require_rejected(
        base,
        "symlinked_directory_inside_vendor_tree",
        replace_with_dir_symlink,
        "symlinked or non-directory entry",
    )

    require_rejected(
        base,
        "symlinked_vendor_root",
        replace_vendor_root_with_symlink,
        "must be a real non-symlink directory",
    )
PY
}

manifest_lock_gitattributes_and_deny_mutations_fail_closed() {
    python3 - "$REPO_ROOT" "$BACKPORT_VALIDATOR" <<'PY'
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib

repo_root, validator = map(pathlib.Path, sys.argv[1:])
vendor_rel = pathlib.Path("vendor/third_party/curve25519-dalek-4.1.3")
lf_rule = "vendor/third_party/curve25519-dalek-4.1.3/** text eol=lf"
copied_files = (
    "Cargo.toml",
    "Cargo.lock",
    "desktop/src-tauri/Cargo.toml",
    "desktop/src-tauri/Cargo.lock",
    ".gitattributes",
    "deny.toml",
)


def make_copy(base_dir: pathlib.Path, name: str) -> pathlib.Path:
    dest = base_dir / name
    for relative in copied_files:
        target = dest / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(repo_root / relative, target)
    shutil.copytree(repo_root / vendor_rel, dest / vendor_rel, symlinks=True)
    return dest


def run_validator(target_root: pathlib.Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(validator), str(target_root)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


def require_rejected(
    base_dir: pathlib.Path,
    case_name: str,
    mutator,
    expected_message: str,
    toml_paths_to_check: tuple[str, ...] = (),
) -> None:
    candidate = make_copy(base_dir, case_name)
    mutator(candidate)
    for rel in toml_paths_to_check:
        tomllib.loads((candidate / rel).read_text())
    result = run_validator(candidate)
    if result.returncode == 0 or expected_message not in result.stdout:
        raise SystemExit(
            f"{case_name} did not fail closed with {expected_message!r}: {result.stdout!r}"
        )


def replace_toml_line(path: pathlib.Path, old: str, new: str) -> None:
    text = path.read_text()
    if text.count(old) != 1:
        raise SystemExit(f"expected single occurrence of {old!r} in {path}")
    path.write_text(text.replace(old, new, 1))


def mutate_lock_curve_block(path: pathlib.Path, replacement_fn) -> None:
    text = path.read_text()
    pattern = re.compile(
        r'(\[\[package\]\]\nname = "curve25519-dalek"\nversion = "4\.1\.3"\n(?:(?!\[\[package\]\]).)*)',
        re.DOTALL,
    )
    matches = list(pattern.finditer(text))
    if len(matches) != 1:
        raise SystemExit(f"expected one curve25519-dalek block in {path}, found {len(matches)}")
    block = matches[0].group(1)
    updated = replacement_fn(block)
    path.write_text(text[: matches[0].start()] + updated + text[matches[0].end() :])


with tempfile.TemporaryDirectory(prefix="arc-curve25519-wiring-mutations.") as temporary:
    base = pathlib.Path(temporary)
    baseline = make_copy(base, "baseline")
    ok = run_validator(baseline)
    if ok.returncode != 0:
        raise SystemExit(f"baseline disposable copy failed: {ok.stdout}")

    require_rejected(
        base,
        "root_manifest_wrong_patch_path",
        lambda root: replace_toml_line(
            root / "Cargo.toml",
            'curve25519-dalek = { path = "vendor/third_party/curve25519-dalek-4.1.3" }\n',
            'curve25519-dalek = { path = "vendor/third_party/other" }\n',
        ),
        "Cargo.toml [patch.crates-io].curve25519-dalek drifted",
        toml_paths_to_check=("Cargo.toml",),
    )

    require_rejected(
        base,
        "root_manifest_missing_patch",
        lambda root: replace_toml_line(
            root / "Cargo.toml",
            'curve25519-dalek = { path = "vendor/third_party/curve25519-dalek-4.1.3" }\n',
            "",
        ),
        "Cargo.toml [patch.crates-io].curve25519-dalek drifted",
        toml_paths_to_check=("Cargo.toml",),
    )

    require_rejected(
        base,
        "desktop_manifest_wrong_patch_path",
        lambda root: replace_toml_line(
            root / "desktop/src-tauri/Cargo.toml",
            'curve25519-dalek = { path = "../../vendor/third_party/curve25519-dalek-4.1.3" }\n',
            'curve25519-dalek = { path = "../../vendor/third_party/other" }\n',
        ),
        "desktop/src-tauri/Cargo.toml [patch.crates-io].curve25519-dalek drifted",
        toml_paths_to_check=("desktop/src-tauri/Cargo.toml",),
    )

    require_rejected(
        base,
        "desktop_manifest_missing_patch",
        lambda root: replace_toml_line(
            root / "desktop/src-tauri/Cargo.toml",
            'curve25519-dalek = { path = "../../vendor/third_party/curve25519-dalek-4.1.3" }\n',
            "",
        ),
        "desktop/src-tauri/Cargo.toml [patch.crates-io].curve25519-dalek drifted",
        toml_paths_to_check=("desktop/src-tauri/Cargo.toml",),
    )

    require_rejected(
        base,
        "root_lock_registry_source",
        lambda root: mutate_lock_curve_block(
            root / "Cargo.lock",
            lambda block: block.replace(
                'version = "4.1.3"\n',
                'version = "4.1.3"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
                1,
            ),
        ),
        "Cargo.lock still locks registry curve25519-dalek",
        toml_paths_to_check=("Cargo.lock",),
    )

    require_rejected(
        base,
        "root_lock_registry_checksum",
        lambda root: mutate_lock_curve_block(
            root / "Cargo.lock",
            lambda block: block.replace(
                'version = "4.1.3"\n',
                'version = "4.1.3"\nchecksum = "97fb8b7c4503de7d6ae7b42ab72a5a59857b4c937ec27a3d4539dba95b5ab2be"\n',
                1,
            ),
        ),
        "Cargo.lock still locks registry curve25519-dalek",
        toml_paths_to_check=("Cargo.lock",),
    )

    require_rejected(
        base,
        "root_lock_wrong_version",
        lambda root: mutate_lock_curve_block(
            root / "Cargo.lock",
            lambda block: block.replace('version = "4.1.3"\n', 'version = "4.1.2"\n', 1),
        ),
        "Cargo.lock locked curve25519-dalek version",
        toml_paths_to_check=("Cargo.lock",),
    )

    require_rejected(
        base,
        "desktop_lock_duplicate_curve",
        lambda root: (root / "desktop/src-tauri/Cargo.lock").write_text(
            (root / "desktop/src-tauri/Cargo.lock").read_text()
            + '\n[[package]]\nname = "curve25519-dalek"\nversion = "4.1.3"\n'
        ),
        "desktop/src-tauri/Cargo.lock must lock exactly one curve25519-dalek entry",
        toml_paths_to_check=("desktop/src-tauri/Cargo.lock",),
    )

    require_rejected(
        base,
        "desktop_lock_registry_source",
        lambda root: mutate_lock_curve_block(
            root / "desktop/src-tauri/Cargo.lock",
            lambda block: block.replace(
                'version = "4.1.3"\n',
                'version = "4.1.3"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\n',
                1,
            ),
        ),
        "desktop/src-tauri/Cargo.lock still locks registry curve25519-dalek",
        toml_paths_to_check=("desktop/src-tauri/Cargo.lock",),
    )

    require_rejected(
        base,
        "gitattributes_missing_lf_rule",
        lambda root: (root / ".gitattributes").write_text(
            "\n".join(
                line
                for line in (root / ".gitattributes").read_text().splitlines()
                if line != lf_rule
            )
            + "\n"
        ),
        ".gitattributes must contain",
    )

    require_rejected(
        base,
        "gitattributes_duplicate_lf_rule",
        lambda root: (root / ".gitattributes").write_text(
            (root / ".gitattributes").read_text() + lf_rule + "\n"
        ),
        ".gitattributes must contain",
    )

    require_rejected(
        base,
        "deny_toml_ignores_advisory_table",
        lambda root: (root / "deny.toml").write_text(
            (root / "deny.toml").read_text()
            + '\n[[advisories.ignore]]\nid = "RUSTSEC-2026-0620"\n'
            + 'reason = "2026-11-29 test: remove later"\n'
        ),
        "deny.toml must not ignore RUSTSEC-2026-0620",
        toml_paths_to_check=("deny.toml",),
    )

    require_rejected(
        base,
        "deny_toml_ignores_advisory_string",
        lambda root: (root / "deny.toml").write_text(
            '[advisories]\nversion = 2\nunsound = "all"\nyanked = "deny"\n'
            'ignore = ["RUSTSEC-2026-0620"]\n'
        ),
        "deny.toml must not ignore RUSTSEC-2026-0620",
        toml_paths_to_check=("deny.toml",),
    )
PY
}

run_test 'live curve25519-dalek backport and CI wiring pass exact validation' \
    live_curve25519_backport_and_ci_wiring_are_exact
run_test 'vendored curve25519-dalek source, constant, diagram, and provenance mutations fail closed' \
    source_and_provenance_mutations_fail_closed
run_test 'vendored curve25519-dalek tree-layout and symlink mutations fail closed' \
    vendor_tree_structure_and_symlink_mutations_fail_closed
run_test 'manifest, lockfile, gitattributes, and deny.toml mutations fail closed' \
    manifest_lock_gitattributes_and_deny_mutations_fail_closed

finish_tests
