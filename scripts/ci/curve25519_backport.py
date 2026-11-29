#!/usr/bin/env python3

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import stat
import sys
import tomllib
from typing import Any


REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
VENDOR_PARTS = ("vendor", "third_party", "curve25519-dalek-4.1.3")
VENDOR_RELATIVE = pathlib.Path(*VENDOR_PARTS)
PROVENANCE_FILENAME = "ARC-PROVENANCE.md"

PACKAGE_NAME = "curve25519-dalek"
PACKAGE_VERSION = "4.1.3"
PACKAGE_LICENSE = "BSD-3-Clause"
ADVISORY_ID = "RUSTSEC-2026-0620"
ARCHIVE_SHA256 = "97fb8b7c4503de7d6ae7b42ab72a5a59857b4c937ec27a3d4539dba95b5ab2be"
UPSTREAM_FILE_COUNT = 63
UPSTREAM_COMMIT = "5312a0311ec40df95be953eacfa8a11b9a34bc54"
UPSTREAM_PATH_IN_VCS = "curve25519-dalek"
UPSTREAM_FIX_COMMIT = "a2279ee75389421eac1b9bb31930b9ffa05b4225"

UPSTREAM_TREE_SHA256 = "4743e7c6445ec35375ccb69108bff0647e5ff642d8a59cb802770d502211f67e"
PATCHED_TREE_SHA256 = "02bfb993eff92b7949079e588d39e00eb48a0a55f205e901400cb849bce7d2d7"
MANIFEST_SHA256 = "ef9a2ca89de6eb3e09adf27478df06d246f27ee025150241e847aff26d78129d"
LICENSE_SHA256 = "cca0bd3c4fcdba74145ef9d49c62337e2c9fbf9368288f11d0547f1b0273219f"
PROVENANCE_SHA256 = "a567ca7e73ddff7c446ac4c87719680a3f79b034d40f11edea7dce0bfc76e1a2"

FIELD_RELATIVE = "src/backend/vector/ifma/field.rs"
CANONICAL_FIELD_SHA256 = "e78789524cad9bdb4be2da87970da0a7852eb823c18a08df54f68683e69e4c0f"
PATCHED_FIELD_SHA256 = "da01aa2645a2759334264fcf5561eccebf5483d170efc94807b2ce27f3d7d8ce"

EDWARDS_RELATIVE = "src/backend/vector/ifma/edwards.rs"
CANONICAL_EDWARDS_SHA256 = "84ca8c236dafe186599294dfbd5fc00f3961b7a631e4add1946c9b1d97aee3cb"
PATCHED_EDWARDS_SHA256 = "849c7b25f11a3dfd19d8dc43891cdef5ca88108e2702318643b5e56dbb436b3d"

OLD_NEGATE_LO = b"        let lo = u64x4::splat(36028797018963664u64);\n"
NEW_NEGATE_LO = b"        let lo = u64x4::splat(72057594037927328u64);\n"
OLD_NEGATE_HI = b"        let hi = u64x4::splat(36028797018963952u64);\n"
NEW_NEGATE_HI = b"        let hi = u64x4::splat(72057594037927904u64);\n"
OLD_EDWARDS_DIAGRAM = b"        //    + |    |16p |16p |16p |\n"
NEW_EDWARDS_DIAGRAM = b"        //    + |    |32p |32p |32p |\n"

GITATTRIBUTES_LF_RULE = "vendor/third_party/curve25519-dalek-4.1.3/** text eol=lf"

MANIFEST_LOCK_BINDINGS = (
    ("Cargo.toml", "Cargo.lock", "vendor/third_party/curve25519-dalek-4.1.3"),
    (
        "desktop/src-tauri/Cargo.toml",
        "desktop/src-tauri/Cargo.lock",
        "../../vendor/third_party/curve25519-dalek-4.1.3",
    ),
)

REQUIRED_PROVENANCE_STRINGS = (
    ARCHIVE_SHA256,
    UPSTREAM_COMMIT,
    UPSTREAM_FIX_COMMIT,
    UPSTREAM_TREE_SHA256,
    PATCHED_TREE_SHA256,
    CANONICAL_FIELD_SHA256,
    PATCHED_FIELD_SHA256,
    CANONICAL_EDWARDS_SHA256,
    PATCHED_EDWARDS_SHA256,
    MANIFEST_SHA256,
    LICENSE_SHA256,
    "https://rustsec.org/advisories/RUSTSEC-2026-0620.html",
    "https://github.com/dalek-cryptography/curve25519-dalek/pull/933",
)

EXPECTED_PATCHED_FILES: dict[str, str] = {
    ".cargo_vcs_info.json": "da154d5c75d8e058534e06edf8bea3404a22522d569877b7c249ba22f8dab66c",
    "CHANGELOG.md": "c1b62cc204693d67a509c5dc89dab51cdc81d95c457e70c8a9e57332e0b81044",
    "Cargo.toml": MANIFEST_SHA256,
    "Cargo.toml.orig": "7b2379b5faff3579525dcd8f676bfb6b2408364b7b3e3996d9f8e09eb8624381",
    "LICENSE": LICENSE_SHA256,
    "Makefile": "077a0ab4ad06f7e041968c7673c265360ce60254506b10820edb48bd38a07d7f",
    "README.md": "5905d6af2da3098f3a095ed09d65b1236bd998fc3be803a626a4024399b6390f",
    "benches/dalek_benchmarks.rs": "0ee0e8cd50cf9621fe40008283078f90e771cdd62d84237b5893acee67e6447c",
    "build.rs": "c479ea95fa9cac8b3374564261c15cfcb110738ddcaa5e0852644b6083bd9189",
    "docs/assets/rustdoc-include-katex-header.html": "088c9bb27bdc5c240c00ff1c06d583d77995d53b76421116609a751ca4a54b59",
    "docs/avx2-notes.md": "47e41778044529299f78906d99d6dfe9c0400acf5ad32e519fa54b6d6bea36dc",
    "docs/ifma-notes.md": "e1fab7acb37c363d391659b2b8cae44844aa1121a074e3752f5ae6b49027d8ac",
    "docs/parallel-formulas.md": "94d620c7fd8a0c9edba320c175cedb5458a37833f3fb5dbe989c540ab8eda4ff",
    "src/backend/mod.rs": "0a9c9afa3e88ee691a344460b76078a884d7a3cc722223cc95e62f4de235379d",
    "src/backend/serial/curve_models/mod.rs": "ac3a6e25659ee804e55064d87010ab69af80a78a149d05796fa3d9e5c5fb0b62",
    "src/backend/serial/fiat_u32/field.rs": "cc4f923ab24efd5f3942133143d6f0fc9e5fff00774cc22b1049e61f48d6c112",
    "src/backend/serial/fiat_u32/mod.rs": "6e36a757f0f804caaebb5a2f0c04754589740279160890d592287edc7d65efcf",
    "src/backend/serial/fiat_u64/field.rs": "1182ecb1321c597ac2f69ad25bce084a689913d0e43d41739783964f2b74d8e0",
    "src/backend/serial/fiat_u64/mod.rs": "6e6f773aa9669a740519d2256421734ddfee60cd6ad7f45156b6b5201c10487d",
    "src/backend/serial/mod.rs": "8c92cec992cf112c0683ed328ecfdfcc08d4732de92a76c882b3062e4549f39c",
    "src/backend/serial/scalar_mul/mod.rs": "a6a4185075faebf984f365b6dcc28c3da6c087d18d811257cd2c0245b41d113e",
    "src/backend/serial/scalar_mul/pippenger.rs": "d9bf40f8a31987a917f8e5b984443b60eb358cc0586c5b46ea6459446684cc64",
    "src/backend/serial/scalar_mul/precomputed_straus.rs": "d26f11fc80a9ca95410007290746d04eaa7c8a85d7b3c686c856560847a6f3b3",
    "src/backend/serial/scalar_mul/straus.rs": "92040d722c6771c3f90c8c86621f5ef9239e1bec237750d2f39c311d5cb7463b",
    "src/backend/serial/scalar_mul/variable_base.rs": "b9bc69189d5a9339a4c05882b736ac65176b6e98eb93008bc5e200b090e386b6",
    "src/backend/serial/scalar_mul/vartime_double_base.rs": "528db8b24adf9a3b50fbe89fe917b0ae9dace30bbcae9f40c0ba3583f1d80ac8",
    "src/backend/serial/u32/constants.rs": "1e62a0897ecca3e4bec3512236160e3b9fc3b089ceccd9d0e2215c9e9765a986",
    "src/backend/serial/u32/field.rs": "1aaefdbf121a7f9787ff6b2e5c370eca97d5a45f1c76df627f5cd430f7b7323d",
    "src/backend/serial/u32/mod.rs": "14fabb2034c68094df508c19517db14e5e3b956b5dac93bd0dd3c125f47f396e",
    "src/backend/serial/u32/scalar.rs": "0ccf76feb3452624f6716b7c8b906d7e0c9eeb3e9e4ad096acac3f1ecc16d416",
    "src/backend/serial/u64/constants.rs": "fa72dc113456cfbe5d34f144e89e1bbe2976b1016b09a278fe1e4b3fda57ab6f",
    "src/backend/serial/u64/field.rs": "a4e90b018c235852da117db1bb87e62a2bbe75725e52c16462705a9c0a25e977",
    "src/backend/serial/u64/mod.rs": "b4aab9c62cf39bafc976b2e03bea503f120b125c30eb0e9e5d5f257b08a3eda4",
    "src/backend/serial/u64/scalar.rs": "0926d7e50c7477ceb300f66c49f44c53c56597fcbd7083ba36f965b6e7a2301d",
    "src/backend/vector/avx2/constants.rs": "95f19d41ad1796d892734ba9125f6442dcb049f6392d31c1ec61d5b4a011102b",
    "src/backend/vector/avx2/edwards.rs": "6734cadeec567675b94b7278c9f4d21f53120a1a6c79b61261cc18b2fbb1d624",
    "src/backend/vector/avx2/field.rs": "9c904f61332c605850dc3a60808dc2981777facdf60ebf5f3bc8a325dea66fff",
    "src/backend/vector/avx2/mod.rs": "e8933b6f1e11255c701eda08bdcbf3593c0c2e169006c13aab26e1c92ebe24d8",
    "src/backend/vector/ifma/constants.rs": "69f06bb74de041842b8780bb13da4f636d2876ae0bb871889a192313f10d3511",
    EDWARDS_RELATIVE: PATCHED_EDWARDS_SHA256,
    FIELD_RELATIVE: PATCHED_FIELD_SHA256,
    "src/backend/vector/ifma/mod.rs": "5feec145182a460e856afe37d9aacac0124e59600e46727752e956ee908dec1e",
    "src/backend/vector/mod.rs": "3fce1ede5a2705640aaa9e509c3c38614cbb5b8882d943fc112b91d00cfdccbf",
    "src/backend/vector/packed_simd.rs": "295f734a1e4d752b6df0b8b0255315e6e6f9947c0abdcb98e0b346ded559f4d1",
    "src/backend/vector/scalar_mul/mod.rs": "c2ae669727ba81a486b447f98561273cd62f76b1c546c55dafdc86c85674e8e7",
    "src/backend/vector/scalar_mul/pippenger.rs": "55db1d720f2cc073352927d3517495b8faf6b368828d50eb1d91a45dfd288e81",
    "src/backend/vector/scalar_mul/precomputed_straus.rs": "4adbab25fe3a26867548cd3fd788bbecab1c7c35270b9adbd59c466f09ecffed",
    "src/backend/vector/scalar_mul/straus.rs": "3dea20f3f30aab82d06fa1416268015d20402c9d3211612549d89199182de810",
    "src/backend/vector/scalar_mul/variable_base.rs": "6506efaf0c50dab542d8a4dcec0c94683296e02866367e777d1c259c41dbfc9b",
    "src/backend/vector/scalar_mul/vartime_double_base.rs": "d1330c64e64343d2e3a79f01fa2b3ba6c004bc270f9796eee3117364cc726ee5",
    "src/constants.rs": "f2de2d3e6c0cedc301475cc6043e0baa1418c677998ebce8863fa04a6e14a6b0",
    "src/diagnostics.rs": "737e956565a9fac8b9b7245c259a3d776227812b4c735eea49abdf5f4b44ff63",
    "src/edwards.rs": "28014a3b0d1b4a4502eea90e812653a6cb6c01b77a9921719a422f808b7a9bbb",
    "src/field.rs": "75fa7d6055d1f19aa9e4a2d231c6f2d4a74dfa62f0eb7e49a40b45462f709a01",
    "src/lib.rs": "d8041dbc74e84df6a01cc0186a80501e5642d421734222950d8e0d5a50fc9701",
    "src/macros.rs": "2d848f7d36d69108f1ff0d641537c726bcefb40721f42ca2180176af14d081f3",
    "src/montgomery.rs": "49a75524b05076d053c67b49f9e9f082fb0c5ec9c723acc8e73611f3c955a812",
    "src/ristretto.rs": "ea4f8f8c3785a8ccf17013610582a8c73d59c60693cf5a6298030a10c142c352",
    "src/scalar.rs": "d60cd7ef2ef08072f9e073a43b3485a631dc732daf22054cceff00f96afaa4af",
    "src/traits.rs": "67dc6e016c53c69225200a8cd2e76f152783d23149a11b7306f5de7cff37d92c",
    "src/window.rs": "2124ce6436f9c9b753605c406de00443002a9f2c81cf2a24cbd0df0f7885f219",
    "tests/build_tests.sh": "3eb54238d60cbe438f9fd0848aa9ce36eab6ea9de8ef655eba2118bf6ffeef3f",
    "vendor/ristretto.sage": "a2f4309ada0afa4156f5a660be4384a0f1f332c12f836199124f48e89310344d",
}


class BackportValidationError(RuntimeError):
    pass


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def tree_sha256(file_hashes: dict[str, str]) -> str:
    rows = [f"{file_hashes[relative]}  {relative}\n".encode() for relative in sorted(file_hashes)]
    return sha256_bytes(b"".join(rows))


def require_regular_directory(path: pathlib.Path, label: str, fix: str) -> None:
    try:
        info = os.lstat(path)
    except OSError as error:
        raise BackportValidationError(f"{label} is missing or unreadable ({path}): {error}; {fix}") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
        raise BackportValidationError(f"{label} must be a real non-symlink directory ({path}); {fix}")


def read_regular_file(path: pathlib.Path, label: str, fix: str) -> bytes:
    try:
        info = os.lstat(path)
    except OSError as error:
        raise BackportValidationError(f"{label} is missing or unreadable ({path}): {error}; {fix}") from error
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise BackportValidationError(f"{label} must be a regular non-symlink file ({path}); {fix}")
    try:
        return path.read_bytes()
    except OSError as error:
        raise BackportValidationError(f"unable to read {label} ({path}): {error}; {fix}") from error


def load_toml_file(path: pathlib.Path, label: str, fix: str) -> dict[str, Any]:
    raw = read_regular_file(path, label, fix)
    try:
        parsed = tomllib.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise BackportValidationError(f"unable to parse {label} ({path}): {error}; {fix}") from error
    if not isinstance(parsed, dict):
        raise BackportValidationError(f"{label} must parse to a TOML table ({path}); {fix}")
    return parsed


def expected_subdirectories() -> set[str]:
    directories: set[str] = set()
    for relative in EXPECTED_PATCHED_FILES:
        parent = pathlib.PurePosixPath(relative).parent
        while str(parent) not in (".", ""):
            directories.add(parent.as_posix())
            parent = parent.parent
    return directories


def validate_vendor_tree(repo_root: pathlib.Path) -> dict[str, str]:
    cursor = repo_root
    for part in VENDOR_PARTS:
        cursor = cursor / part
        require_regular_directory(
            cursor,
            f"vendored {PACKAGE_NAME} path component",
            f"restore {VENDOR_RELATIVE.as_posix()} as a real unlinked directory tree",
        )
    vendor_root = cursor

    regular_files: dict[str, pathlib.Path] = {}
    actual_dirs: set[str] = set()
    for dirpath, dirnames, filenames in os.walk(vendor_root, followlinks=False):
        current_dir = pathlib.Path(dirpath)
        for dirname in sorted(dirnames):
            entry = current_dir / dirname
            rel = entry.relative_to(vendor_root).as_posix()
            try:
                info = os.lstat(entry)
            except OSError as error:
                raise BackportValidationError(
                    f"unable to inspect vendored directory entry {rel}: {error}; "
                    f"restore {VENDOR_RELATIVE.as_posix()} from canonical {PACKAGE_NAME} {PACKAGE_VERSION}"
                ) from error
            if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
                raise BackportValidationError(
                    f"vendored {PACKAGE_NAME} contains a symlinked or non-directory entry {rel}; "
                    f"remove symlinks and restore canonical {PACKAGE_NAME} {PACKAGE_VERSION} files"
                )
            actual_dirs.add(rel)

        for filename in sorted(filenames):
            entry = current_dir / filename
            rel = entry.relative_to(vendor_root).as_posix()
            try:
                info = os.lstat(entry)
            except OSError as error:
                raise BackportValidationError(
                    f"unable to inspect vendored file entry {rel}: {error}; "
                    f"restore {VENDOR_RELATIVE.as_posix()} from canonical {PACKAGE_NAME} {PACKAGE_VERSION}"
                ) from error
            if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
                raise BackportValidationError(
                    f"vendored {PACKAGE_NAME} contains a symlinked or non-regular file {rel}; "
                    f"remove symlinks/special files and keep only regular archive files plus {PROVENANCE_FILENAME}"
                )
            regular_files[rel] = entry

    arc_files = sorted(
        rel for rel, path in regular_files.items() if path.name.startswith("ARC-")
    )
    if arc_files != [PROVENANCE_FILENAME]:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} must contain exactly one ARC provenance file ({PROVENANCE_FILENAME}), "
            f"found {arc_files}; keep only {VENDOR_RELATIVE.as_posix()}/{PROVENANCE_FILENAME}"
        )

    upstream_paths = {
        rel: path for rel, path in regular_files.items() if rel != PROVENANCE_FILENAME
    }
    expected_path_set = set(EXPECTED_PATCHED_FILES)
    actual_path_set = set(upstream_paths)
    missing = sorted(expected_path_set - actual_path_set)
    extra = sorted(actual_path_set - expected_path_set)
    if missing or extra or len(upstream_paths) != UPSTREAM_FILE_COUNT:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} archive-member set drifted "
            f"(count={len(upstream_paths)}, expected={UPSTREAM_FILE_COUNT}, missing={missing}, extra={extra}); "
            f"restore exact {UPSTREAM_FILE_COUNT} canonical crates.io archive files in {VENDOR_RELATIVE.as_posix()}"
        )

    expected_dirs = expected_subdirectories()
    extra_dirs = sorted(actual_dirs - expected_dirs)
    missing_dirs = sorted(expected_dirs - actual_dirs)
    if extra_dirs or missing_dirs:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} directory layout drifted (extra={extra_dirs}, missing={missing_dirs}); "
            f"remove stray directories under {VENDOR_RELATIVE.as_posix()}"
        )

    file_bytes: dict[str, bytes] = {}
    file_hashes: dict[str, str] = {}
    for rel in sorted(upstream_paths):
        data = read_regular_file(
            upstream_paths[rel],
            f"vendored {PACKAGE_NAME} file {rel}",
            f"restore {VENDOR_RELATIVE.as_posix()}/{rel} from canonical {PACKAGE_NAME} {PACKAGE_VERSION}",
        )
        file_bytes[rel] = data
        file_hashes[rel] = sha256_bytes(data)

    if file_hashes["Cargo.toml"] != MANIFEST_SHA256:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} Cargo.toml SHA-256 drifted ({file_hashes['Cargo.toml']}); "
            f"restore unchanged crates.io Cargo.toml (expected {MANIFEST_SHA256})"
        )
    try:
        crate_manifest = tomllib.loads(file_bytes["Cargo.toml"].decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} Cargo.toml is invalid: {error}; "
            f"restore unchanged crates.io Cargo.toml"
        ) from error
    package = crate_manifest.get("package", {})
    if not isinstance(package, dict) or (
        package.get("name"),
        package.get("version"),
        package.get("license"),
    ) != (PACKAGE_NAME, PACKAGE_VERSION, PACKAGE_LICENSE):
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} Cargo.toml package identity drifted; "
            f"keep {PACKAGE_NAME} {PACKAGE_VERSION} ({PACKAGE_LICENSE}) unchanged"
        )

    if file_hashes["LICENSE"] != LICENSE_SHA256:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} LICENSE SHA-256 drifted ({file_hashes['LICENSE']}); "
            f"restore unchanged crates.io LICENSE (expected {LICENSE_SHA256})"
        )

    try:
        vcs_info = json.loads(file_bytes[".cargo_vcs_info.json"].decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} .cargo_vcs_info.json is invalid: {error}; "
            f"restore unchanged crates.io .cargo_vcs_info.json"
        ) from error
    if vcs_info != {
        "git": {"sha1": UPSTREAM_COMMIT},
        "path_in_vcs": UPSTREAM_PATH_IN_VCS,
    }:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} .cargo_vcs_info.json drifted ({vcs_info!r}); "
            f"restore canonical upstream commit {UPSTREAM_COMMIT}"
        )

    provenance_bytes = read_regular_file(
        vendor_root / PROVENANCE_FILENAME,
        f"vendored {PACKAGE_NAME} {PROVENANCE_FILENAME}",
        f"restore {VENDOR_RELATIVE.as_posix()}/{PROVENANCE_FILENAME} (expected SHA-256 {PROVENANCE_SHA256})",
    )
    actual_provenance_sha = sha256_bytes(provenance_bytes)
    if actual_provenance_sha != PROVENANCE_SHA256:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} {PROVENANCE_FILENAME} SHA-256 drifted ({actual_provenance_sha}); "
            f"restore reviewed {PROVENANCE_FILENAME} (expected {PROVENANCE_SHA256})"
        )
    try:
        provenance_text = provenance_bytes.decode("utf-8")
    except UnicodeDecodeError as error:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} {PROVENANCE_FILENAME} is not UTF-8: {error}; "
            f"restore reviewed {PROVENANCE_FILENAME}"
        ) from error
    for required_value in REQUIRED_PROVENANCE_STRINGS:
        if provenance_text.count(required_value) != 1:
            raise BackportValidationError(
                f"vendored {PACKAGE_NAME} {PROVENANCE_FILENAME} must contain {required_value!r} exactly once; "
                f"restore reviewed {PROVENANCE_FILENAME}"
            )

    patched_field = file_bytes[FIELD_RELATIVE]
    for old_line, new_line, label in (
        (OLD_NEGATE_LO, NEW_NEGATE_LO, "IFMA negate_lazy 32p lo constant (72057594037927328u64)"),
        (OLD_NEGATE_HI, NEW_NEGATE_HI, "IFMA negate_lazy 32p hi constant (72057594037927904u64)"),
    ):
        if old_line in patched_field:
            raise BackportValidationError(
                f"vulnerable 16p constant remains in {FIELD_RELATIVE}; "
                f"apply {label} from upstream PR 933 ({UPSTREAM_FIX_COMMIT})"
            )
        if patched_field.count(new_line) != 1:
            raise BackportValidationError(
                f"missing exact {label} in {FIELD_RELATIVE}; "
                f"apply upstream PR 933 ({UPSTREAM_FIX_COMMIT}) cleanly"
            )

    patched_edwards = file_bytes[EDWARDS_RELATIVE]
    if OLD_EDWARDS_DIAGRAM in patched_edwards:
        raise BackportValidationError(
            f"stale 16p Edwards diagram remains in {EDWARDS_RELATIVE}; "
            f"update the three diagram labels from 16p to 32p per upstream PR 933 ({UPSTREAM_FIX_COMMIT})"
        )
    if patched_edwards.count(NEW_EDWARDS_DIAGRAM) != 1:
        raise BackportValidationError(
            f"missing exact 32p Edwards diagram line in {EDWARDS_RELATIVE}; "
            f"apply upstream PR 933 ({UPSTREAM_FIX_COMMIT}) cleanly"
        )

    canonical_field = patched_field.replace(NEW_NEGATE_LO, OLD_NEGATE_LO, 1).replace(
        NEW_NEGATE_HI, OLD_NEGATE_HI, 1
    )
    canonical_edwards = patched_edwards.replace(NEW_EDWARDS_DIAGRAM, OLD_EDWARDS_DIAGRAM, 1)

    actual_canonical_field_sha = sha256_bytes(canonical_field)
    actual_canonical_edwards_sha = sha256_bytes(canonical_edwards)

    if file_hashes[FIELD_RELATIVE] != PATCHED_FIELD_SHA256:
        raise BackportValidationError(
            f"patched {FIELD_RELATIVE} SHA-256 drifted ({file_hashes[FIELD_RELATIVE]}); "
            f"keep only the two 32p negate_lazy constants changed over canonical 4.1.3 (expected {PATCHED_FIELD_SHA256})"
        )
    if actual_canonical_field_sha != CANONICAL_FIELD_SHA256:
        raise BackportValidationError(
            f"reconstructed canonical {FIELD_RELATIVE} SHA-256 drifted ({actual_canonical_field_sha}); "
            f"re-apply only the two 32p constants onto canonical crates.io 4.1.3 (expected {CANONICAL_FIELD_SHA256})"
        )
    if file_hashes[EDWARDS_RELATIVE] != PATCHED_EDWARDS_SHA256:
        raise BackportValidationError(
            f"patched {EDWARDS_RELATIVE} SHA-256 drifted ({file_hashes[EDWARDS_RELATIVE]}); "
            f"keep only the 16p->32p diagram line changed over canonical 4.1.3 (expected {PATCHED_EDWARDS_SHA256})"
        )
    if actual_canonical_edwards_sha != CANONICAL_EDWARDS_SHA256:
        raise BackportValidationError(
            f"reconstructed canonical {EDWARDS_RELATIVE} SHA-256 drifted ({actual_canonical_edwards_sha}); "
            f"re-apply only the 16p->32p diagram line onto canonical crates.io 4.1.3 (expected {CANONICAL_EDWARDS_SHA256})"
        )

    drifted_files = [
        rel
        for rel in sorted(EXPECTED_PATCHED_FILES)
        if file_hashes[rel] != EXPECTED_PATCHED_FILES[rel]
    ]
    if drifted_files:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} files drifted from canonical 4.1.3 archive: {drifted_files}; "
            f"restore unmodified crates.io bytes for those files in {VENDOR_RELATIVE.as_posix()}"
        )

    actual_patched_tree_sha = tree_sha256(file_hashes)
    if actual_patched_tree_sha != PATCHED_TREE_SHA256:
        raise BackportValidationError(
            f"vendored {PACKAGE_NAME} patched tree SHA-256 drifted ({actual_patched_tree_sha}); "
            f"expected {PATCHED_TREE_SHA256}"
        )

    canonical_hashes = dict(file_hashes)
    canonical_hashes[FIELD_RELATIVE] = actual_canonical_field_sha
    canonical_hashes[EDWARDS_RELATIVE] = actual_canonical_edwards_sha
    actual_canonical_tree_sha = tree_sha256(canonical_hashes)
    if actual_canonical_tree_sha != UPSTREAM_TREE_SHA256:
        raise BackportValidationError(
            f"reconstructed canonical {PACKAGE_NAME} tree SHA-256 drifted ({actual_canonical_tree_sha}); "
            f"restore exact crates.io {PACKAGE_VERSION} archive {ARCHIVE_SHA256} (expected tree {UPSTREAM_TREE_SHA256})"
        )

    return {
        "canonical_tree_sha256": actual_canonical_tree_sha,
        "patched_tree_sha256": actual_patched_tree_sha,
        "canonical_field_sha256": actual_canonical_field_sha,
        "patched_field_sha256": file_hashes[FIELD_RELATIVE],
        "canonical_edwards_sha256": actual_canonical_edwards_sha,
        "patched_edwards_sha256": file_hashes[EDWARDS_RELATIVE],
        "manifest_sha256": file_hashes["Cargo.toml"],
        "license_sha256": file_hashes["LICENSE"],
        "provenance_sha256": actual_provenance_sha,
    }


def validate_manifest_and_lock(
    repo_root: pathlib.Path,
    manifest_rel: str,
    lock_rel: str,
    expected_patch_path: str,
) -> None:
    vendor_resolved = (repo_root / VENDOR_RELATIVE).resolve(strict=True)
    repo_resolved = repo_root.resolve(strict=True)

    manifest_path = repo_root / manifest_rel
    manifest = load_toml_file(
        manifest_path,
        manifest_rel,
        f'set [patch.crates-io] {PACKAGE_NAME} = {{ path = "{expected_patch_path}" }} in {manifest_rel}',
    )
    patch = manifest.get("patch", {}).get("crates-io", {}).get(PACKAGE_NAME)
    expected_patch = {"path": expected_patch_path}
    if patch != expected_patch:
        raise BackportValidationError(
            f"{manifest_rel} [patch.crates-io].{PACKAGE_NAME} drifted ({patch!r}); "
            f'set {PACKAGE_NAME} = {{ path = "{expected_patch_path}" }} in {manifest_rel}'
        )
    try:
        resolved_patch = (manifest_path.parent / patch["path"]).resolve(strict=True)
    except OSError as error:
        raise BackportValidationError(
            f"{manifest_rel} {PACKAGE_NAME} patch path cannot be resolved: {error}; "
            f"ensure {VENDOR_RELATIVE.as_posix()} exists"
        ) from error
    if resolved_patch != vendor_resolved:
        raise BackportValidationError(
            f"{manifest_rel} {PACKAGE_NAME} patch resolves to {resolved_patch}, outside {vendor_resolved}; "
            f'bind {manifest_rel} to "{expected_patch_path}"'
        )
    try:
        resolved_patch.relative_to(repo_resolved)
    except ValueError as error:
        raise BackportValidationError(
            f"{manifest_rel} {PACKAGE_NAME} patch escapes repository root; "
            f'bind {manifest_rel} to "{expected_patch_path}"'
        ) from error

    lock_path = repo_root / lock_rel
    lock = load_toml_file(
        lock_path,
        lock_rel,
        f"re-lock {lock_rel} against the local {VENDOR_RELATIVE.as_posix()} patch",
    )
    packages = lock.get("package")
    if not isinstance(packages, list):
        raise BackportValidationError(
            f"{lock_rel} has no [[package]] list; regenerate {lock_rel} with Cargo"
        )
    matches = [
        pkg for pkg in packages if isinstance(pkg, dict) and pkg.get("name") == PACKAGE_NAME
    ]
    if len(matches) != 1:
        raise BackportValidationError(
            f"{lock_rel} must lock exactly one {PACKAGE_NAME} entry, found {len(matches)}; "
            f"re-lock {lock_rel} so only local {PACKAGE_NAME} {PACKAGE_VERSION} is resolved"
        )
    locked = matches[0]
    if locked.get("version") != PACKAGE_VERSION:
        raise BackportValidationError(
            f"{lock_rel} locked {PACKAGE_NAME} version {locked.get('version')!r}, expected {PACKAGE_VERSION!r}; "
            f"re-lock {lock_rel} against {VENDOR_RELATIVE.as_posix()}"
        )
    for forbidden in ("source", "checksum"):
        if forbidden in locked:
            raise BackportValidationError(
                f"{lock_rel} still locks registry {PACKAGE_NAME} ({forbidden} is present); "
                f"re-lock {lock_rel} against the local [patch.crates-io] path so neither source nor checksum is present"
            )


def validate_gitattributes(repo_root: pathlib.Path) -> None:
    attributes_path = repo_root / ".gitattributes"
    raw = read_regular_file(
        attributes_path,
        ".gitattributes",
        f"add `{GITATTRIBUTES_LF_RULE}` to .gitattributes",
    )
    try:
        lines = raw.decode("utf-8").splitlines()
    except UnicodeDecodeError as error:
        raise BackportValidationError(
            f".gitattributes is not valid UTF-8: {error}; save .gitattributes as UTF-8 with `{GITATTRIBUTES_LF_RULE}`"
        ) from error
    if lines.count(GITATTRIBUTES_LF_RULE) != 1:
        raise BackportValidationError(
            f".gitattributes must contain `{GITATTRIBUTES_LF_RULE}` exactly once (found {lines.count(GITATTRIBUTES_LF_RULE)}); "
            f"pin vendored {PACKAGE_NAME} bytes to LF in .gitattributes"
        )


def validate_deny_policy(repo_root: pathlib.Path) -> None:
    deny_path = repo_root / "deny.toml"
    deny = load_toml_file(
        deny_path,
        "deny.toml",
        f"keep deny.toml valid and do not ignore {ADVISORY_ID}",
    )
    advisories = deny.get("advisories")
    if not isinstance(advisories, dict):
        raise BackportValidationError(
            "deny.toml is missing [advisories]; restore the [advisories] table in deny.toml"
        )
    ignore = advisories.get("ignore", [])
    if not isinstance(ignore, list):
        raise BackportValidationError(
            "deny.toml [advisories].ignore must be a list; fix deny.toml"
        )
    for entry in ignore:
        entry_id = entry if isinstance(entry, str) else entry.get("id") if isinstance(entry, dict) else None
        if isinstance(entry_id, str) and entry_id.upper() == ADVISORY_ID:
            raise BackportValidationError(
                f"deny.toml must not ignore {ADVISORY_ID}; "
                f"remove {ADVISORY_ID} from [advisories].ignore and rely on the verified vendored backport plus registry-shadow audit"
            )


def validate_backport(repo_root: pathlib.Path | str | None = None) -> dict[str, str]:
    root = REPO_ROOT if repo_root is None else pathlib.Path(repo_root)
    require_regular_directory(
        root,
        "repository root",
        "pass a real non-symlink repository root directory containing the vendored backport",
    )
    digests = validate_vendor_tree(root)
    for manifest_rel, lock_rel, expected_patch_path in MANIFEST_LOCK_BINDINGS:
        validate_manifest_and_lock(root, manifest_rel, lock_rel, expected_patch_path)
    validate_gitattributes(root)
    validate_deny_policy(root)
    return digests


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            f"Validate the vendored {PACKAGE_NAME} {PACKAGE_VERSION} backport for {ADVISORY_ID}."
        )
    )
    parser.add_argument(
        "repo_root",
        nargs="?",
        type=pathlib.Path,
        default=None,
        help="Optional repository root directory to validate (defaults to this checkout).",
    )
    args = parser.parse_args(argv)
    try:
        digests = validate_backport(args.repo_root)
    except BackportValidationError as error:
        print(f"curve25519_backport: {error}", file=sys.stderr)
        return 1
    print(
        f"curve25519_backport: OK ({PACKAGE_NAME} {PACKAGE_VERSION}, "
        f"canonical_tree={digests['canonical_tree_sha256'][:12]}, "
        f"patched_tree={digests['patched_tree_sha256'][:12]})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
