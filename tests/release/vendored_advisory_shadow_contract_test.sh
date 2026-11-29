#!/usr/bin/env bash
set -uo pipefail

TEST_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH='' cd -- "$TEST_DIR/../.." && pwd)"
# shellcheck source=/dev/null
. "$TEST_DIR/helpers/testlib.sh"

SHADOW_HELPER="$REPO_ROOT/scripts/ci/vendored-advisory-shadow.py"
CARGO_DENY_RUNNER="$REPO_ROOT/scripts/ci/run-cargo-deny.sh"
RELEASE_TEST_RUNNER="$TEST_DIR/run.sh"
DENY_CONFIG="$REPO_ROOT/deny.toml"

live_root_metadata_shadows_exact_reachable_registry_identities() {
    python3 - "$REPO_ROOT" "$SHADOW_HELPER" <<'PY'
import json
import os
import pathlib
import subprocess
import sys
import tempfile

root, helper = map(pathlib.Path, sys.argv[1:])
registry_source = "registry+https://github.com/rust-lang/crates.io-index"
specs = {
    "wasmer-derive": (
        "6.1.0",
        "c546f3380840cd63fdcc390f04cd19002f2dfa19b4691b77ecbd27642bd93452",
    ),
    "shared-buffer": (
        "0.1.4",
        "f6c99835bad52957e7aa241d3975ed17c1e5f8c92026377d117a606f36b84b16",
    ),
    "wasmer-compiler": (
        "6.1.0",
        "4946475adc0af265af8f10aadf4d4a3c64845bcd3801c655bdd81ce5e3ee869b",
    ),
    "curve25519-dalek": (
        "4.1.3",
        "97fb8b7c4503de7d6ae7b42ab72a5a59857b4c937ec27a3d4539dba95b5ab2be",
    ),
}

metadata = subprocess.run(
    [
        "cargo",
        "metadata",
        "--manifest-path",
        str(root / "Cargo.toml"),
        "--format-version",
        "1",
        "--locked",
        "--offline",
    ],
    check=True,
    stdout=subprocess.PIPE,
    text=True,
    env={**os.environ, "CARGO_TERM_COLOR": "never"},
).stdout

with tempfile.TemporaryDirectory(prefix="arc-root-advisory-shadow.") as temporary:
    temporary = pathlib.Path(temporary)
    actual_path = temporary / "actual.json"
    shadow_path = temporary / "shadow.json"
    actual_path.write_text(metadata)
    result = subprocess.run(
        [sys.executable, str(helper), "rewrite-metadata", "root", str(actual_path), str(shadow_path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    if result.returncode:
        raise SystemExit(f"live root registry-shadow rewrite failed: {result.stdout}")
    actual = json.loads(metadata)
    shadow_text = shadow_path.read_text()
    shadow = json.loads(shadow_text)
    if (
        len(shadow["packages"]) != len(specs)
        or len(shadow["workspace_members"]) != len(specs)
        or len(shadow["resolve"]["nodes"]) != len(specs)
    ):
        raise SystemExit(f"root shadow cardinality drifted: {len(shadow['packages'])}")
    for name, (version, checksum) in specs.items():
        originals = [package for package in actual["packages"] if package["name"] == name]
        packages = [package for package in shadow["packages"] if package["name"] == name]
        if len(originals) != 1 or len(packages) != 1:
            raise SystemExit(f"{name} package cardinality drifted")
        if originals[0]["id"] in shadow_text:
            raise SystemExit(f"{name} local identity survived the shadow rewrite")
        expected_id = f"{registry_source}#{name}@{version}"
        package = packages[0]
        if (
            package["id"],
            package["source"],
            package["checksum"],
        ) != (expected_id, registry_source, checksum):
            raise SystemExit(f"{name} canonical shadow identity drifted: {package}")
        if not any(node["id"] == expected_id for node in shadow["resolve"]["nodes"]):
            raise SystemExit(f"{name} canonical identity is absent from the resolved graph")
PY
}

root_metadata_rewrite_rejects_missing_extra_and_unreachable_patches() {
    python3 - "$REPO_ROOT" "$SHADOW_HELPER" <<'PY'
import copy
import json
import os
import pathlib
import subprocess
import sys
import tempfile

root, helper = map(pathlib.Path, sys.argv[1:])
metadata = json.loads(
    subprocess.run(
        ["cargo", "metadata", "--locked", "--offline", "--format-version", "1"],
        cwd=root,
        check=True,
        stdout=subprocess.PIPE,
        text=True,
        env={**os.environ, "CARGO_TERM_COLOR": "never"},
    ).stdout
)
by_name = {
    package["name"]: package
    for package in metadata["packages"]
    if package["name"]
    in {"wasmer-derive", "shared-buffer", "wasmer-compiler", "curve25519-dalek"}
}


def run(candidate, directory):
    actual = directory / "actual.json"
    shadow = directory / "shadow.json"
    actual.write_text(json.dumps(candidate))
    return subprocess.run(
        [sys.executable, str(helper), "rewrite-metadata", "root", str(actual), str(shadow)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


def require_failure(candidate, label, directory):
    result = run(candidate, directory)
    if result.returncode == 0:
        raise SystemExit(f"{label} did not fail closed")


with tempfile.TemporaryDirectory(prefix="arc-root-advisory-shadow-negative.") as temporary:
    temporary = pathlib.Path(temporary)

    missing = copy.deepcopy(metadata)
    missing["packages"] = [
        package for package in missing["packages"] if package["name"] != "shared-buffer"
    ]
    require_failure(missing, "missing reviewed path package", temporary)

    missing_curve = copy.deepcopy(metadata)
    missing_curve["packages"] = [
        package for package in missing_curve["packages"] if package["name"] != "curve25519-dalek"
    ]
    require_failure(missing_curve, "missing curve25519-dalek path package", temporary)

    extra = copy.deepcopy(metadata)
    extra["packages"].append(copy.deepcopy(by_name["wasmer-compiler"]))
    require_failure(extra, "additional reviewed-name package", temporary)

    unreachable = copy.deepcopy(metadata)
    target_id = by_name["wasmer-derive"]["id"]
    for node in unreachable["resolve"]["nodes"]:
        node["deps"] = [dependency for dependency in node["deps"] if dependency["pkg"] != target_id]
        node["dependencies"] = [
            dependency for dependency in node["dependencies"] if dependency != target_id
        ]
    require_failure(unreachable, "unreachable reviewed path package", temporary)

    unreachable_curve = copy.deepcopy(metadata)
    curve_id = by_name["curve25519-dalek"]["id"]
    for node in unreachable_curve["resolve"]["nodes"]:
        node["deps"] = [dependency for dependency in node["deps"] if dependency["pkg"] != curve_id]
        node["dependencies"] = [
            dependency for dependency in node["dependencies"] if dependency != curve_id
        ]
    require_failure(unreachable_curve, "unreachable curve25519-dalek path package", temporary)

    checksummed = copy.deepcopy(metadata)
    target = next(package for package in checksummed["packages"] if package["name"] == "shared-buffer")
    target["checksum"] = "0" * 64
    require_failure(checksummed, "pre-shadow checksummed path package", temporary)

    collision = copy.deepcopy(metadata)
    collision["metadata"] = {
        "collision": (
            "registry+https://github.com/rust-lang/crates.io-index"
            "#shared-buffer@0.1.4"
        )
    }
    require_failure(collision, "pre-existing canonical registry identity", temporary)

    curve_collision = copy.deepcopy(metadata)
    curve_collision["metadata"] = {
        "collision": (
            "registry+https://github.com/rust-lang/crates.io-index"
            "#curve25519-dalek@4.1.3"
        )
    }
    require_failure(curve_collision, "pre-existing canonical curve25519-dalek registry identity", temporary)
PY
}

shadow_reports_verify_reviewed_backports_and_fail_closed() {
    python3 - "$SHADOW_HELPER" "$DENY_CONFIG" <<'PY'
import copy
import json
import pathlib
import subprocess
import sys
import tempfile
import tomllib

helper, real_deny_path = map(pathlib.Path, sys.argv[1:])
repository_ignored = [
    entry["id"] for entry in tomllib.loads(real_deny_path.read_text())["advisories"]["ignore"]
]
registry_source = "registry+https://github.com/rust-lang/crates.io-index"


def warning_finding(
    advisory_id,
    package_name="wasmer-derive",
    version="6.1.0",
    aliases=None,
    kind="unsound",
    patched=None,
    unaffected=None,
):
    return {
        "advisory": {
            "aliases": list(aliases) if aliases is not None else [],
            "categories": [],
            "collection": "crates",
            "cvss": None,
            "date": "2099-01-01",
            "description": "fixture",
            "expect-deleted": False,
            "id": advisory_id,
            "informational": kind,
            "keywords": [],
            "license": "CC0-1.0",
            "package": package_name,
            "references": [],
            "related": [],
            "source": None,
            "title": "fixture",
            "url": "https://example.invalid/advisory",
            "withdrawn": None,
        },
        "affected": None,
        "kind": kind,
        "package": {
            "checksum": None,
            "dependencies": [],
            "name": package_name,
            "replace": None,
            "source": registry_source,
            "version": version,
        },
        "versions": {
            "patched": list(patched) if patched is not None else [],
            "unaffected": list(unaffected) if unaffected is not None else [],
        },
    }


def curve_finding(aliases=None, affected=None):
    return {
        "advisory": {
            "aliases": list(aliases) if aliases is not None else [],
            "categories": ["crypto-failure"],
            "collection": "crates",
            "cvss": None,
            "date": "2026-11-29",
            "description": "fixture",
            "expect-deleted": False,
            "id": "RUSTSEC-2026-0620",
            "informational": None,
            "keywords": [],
            "license": "CC0-1.0",
            "package": "curve25519-dalek",
            "references": [],
            "related": [],
            "source": None,
            "title": "Scalar Multiplication Arithmetic Bug in AVX-512 Backend",
            "url": "https://github.com/dalek-cryptography/curve25519-dalek/issues/934",
            "withdrawn": None,
        },
        "affected": (
            {"arch": ["x86_64"], "os": [], "functions": {}}
            if affected is None
            else affected
        ),
        "package": {
            "checksum": None,
            "dependencies": [],
            "name": "curve25519-dalek",
            "replace": None,
            "source": registry_source,
            "version": "4.1.3",
        },
        "versions": {"patched": [">=5.1.0"], "unaffected": ["<1.1.0"]},
    }


def glib_finding():
    return warning_finding(
        "RUSTSEC-2024-0429",
        package_name="glib",
        version="0.18.5",
        aliases=["GHSA-wrw7-89jp-8q8g"],
        kind="unsound",
        patched=[">=0.20.0"],
        unaffected=["<0.15.0"],
    )


def advisory_diagnostic(code, advisory_id, package_name):
    return {
        "fields": {
            "advisory": {"id": advisory_id, "package": package_name},
            "code": code,
            "graphs": [],
            "labels": [],
            "message": "fixture",
            "notes": [],
            "severity": "error",
        },
        "type": "diagnostic",
    }


def summary_entry(errors):
    return {
        "fields": {"advisories": {"errors": errors, "helps": 0, "notes": 0, "warnings": 0}},
        "type": "summary",
    }


def make_report(dependency_count, vulnerabilities, warnings):
    return {
        "lockfile": {"dependency-count": dependency_count},
        "settings": {
            "ignore": [],
            "informational_warnings": ["notice", "unmaintained", "unsound"],
            "severity": None,
            "target_arch": [],
            "target_os": [],
        },
        "vulnerabilities": vulnerabilities,
        "warnings": warnings,
    }


def run_verify(profile, report, diagnostics, scan_exit, directory, deny_override=None):
    report_path = directory / "report.jsonl"
    diagnostics_path = directory / "diagnostics.jsonl"
    report_path.write_text(json.dumps(report) + "\n")
    diagnostics_path.write_text("\n".join(json.dumps(item) for item in diagnostics) + "\n")
    return subprocess.run(
        [
            sys.executable,
            str(helper),
            "verify-report",
            profile,
            str(report_path),
            str(diagnostics_path),
            str(shadow_deny_path if deny_override is None else deny_override),
            str(scan_exit),
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


def require_success(profile, report, diagnostics, scan_exit, label, directory):
    result = run_verify(profile, report, diagnostics, scan_exit, directory)
    if result.returncode != 0:
        raise SystemExit(f"{label} failed: {result.stdout}")


def require_failure(profile, report, diagnostics, scan_exit, label, directory, deny_override=None):
    result = run_verify(profile, report, diagnostics, scan_exit, directory, deny_override)
    if result.returncode == 0:
        raise SystemExit(f"{label} did not fail closed")


with tempfile.TemporaryDirectory(prefix="arc-root-advisory-report.") as temporary:
    temporary = pathlib.Path(temporary)
    shadow_deny_path = temporary / "shadow-deny.toml"
    policy = subprocess.run(
        [sys.executable, str(helper), "write-policy", str(real_deny_path), str(shadow_deny_path)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    if policy.returncode:
        raise SystemExit(f"suppression-free policy generation failed: {policy.stdout}")
    shadow_policy = tomllib.loads(shadow_deny_path.read_text())
    if shadow_policy.get("advisories", {}).get("ignore") != []:
        raise SystemExit("registry-shadow policy retained repository suppressions")
    if "RUSTSEC-2024-0436" not in repository_ignored:
        raise SystemExit("suppression visibility fixture is no longer present in repository policy")
    policy_head = '[advisories]\nversion = 2\nunsound = "all"\nyanked = "deny"\n'
    for label, ignore_toml, expected in (
        ("a bare id", 'ignore = ["RUSTSEC-2099-0001"]\n', "needs an id and a reason"),
        ("a table without a reason", 'ignore = [{ id = "RUSTSEC-2099-0001" }]\n', "needs an id and a reason"),
        (
            "an undated reason",
            'ignore = [{ id = "RUSTSEC-2099-0001", reason = "unreachable here; remove on upgrade" }]\n',
            "must start with the date it was added",
        ),
        (
            "a reason with no removal condition",
            'ignore = [{ id = "RUSTSEC-2099-0001", reason = "2026-11-20 owner: unreachable here" }]\n',
            "must start with the date it was added",
        ),
        (
            "a malformed id",
            'ignore = [{ id = "RUSTSEC-99", reason = "2026-11-20 owner: unreachable here; remove on upgrade" }]\n',
            "is not a RUSTSEC or GHSA id",
        ),
        (
            "suppressed curve25519 backport advisory",
            'ignore = [{ id = "RUSTSEC-2026-0620", reason = "2026-11-29 owner: backported; remove on upgrade" }]\n',
            "must not suppress reviewed backport advisories",
        ),
        (
            "suppressed glib backport advisory",
            'ignore = [{ id = "RUSTSEC-2024-0429", reason = "2026-11-29 owner: backported; remove on upgrade" }]\n',
            "must not suppress reviewed backport advisories",
        ),
        (
            "suppressed glib backport alias",
            'ignore = [{ id = "GHSA-wrw7-89jp-8q8g", reason = "2026-11-29 owner: backported; remove on upgrade" }]\n',
            "must not suppress reviewed backport advisories",
        ),
    ):
        candidate_path = temporary / "candidate-deny.toml"
        candidate_path.write_text(policy_head + ignore_toml)
        candidate = subprocess.run(
            [sys.executable, str(helper), "write-policy", str(candidate_path), str(temporary / "candidate-shadow.toml")],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            check=False,
        )
        if candidate.returncode == 0 or expected not in candidate.stdout:
            raise SystemExit(f"write-policy accepted {label}: {candidate.stdout}")

    root_report = make_report(4, [curve_finding()], {})
    root_diags = [
        advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
        summary_entry(1),
    ]
    require_success("root", root_report, root_diags, 1, "reviewed root report", temporary)

    compact_affected = make_report(4, [curve_finding(affected={"arch": ["x86_64"]})], {})
    require_success(
        "root",
        compact_affected,
        root_diags,
        1,
        "reviewed root report with compact affected object",
        temporary,
    )

    desktop_report = make_report(2, [curve_finding()], {"unsound": [glib_finding()]})
    desktop_diags = [
        advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
        advisory_diagnostic("unsound", "RUSTSEC-2024-0429", "glib"),
        summary_entry(2),
    ]
    require_success("desktop", desktop_report, desktop_diags, 1, "reviewed desktop report", temporary)

    require_failure(
        "root",
        make_report(4, [], {}),
        [summary_entry(0)],
        0,
        "missing curve25519-dalek advisory on root",
        temporary,
    )
    require_failure(
        "desktop",
        make_report(2, [], {"unsound": [glib_finding()]}),
        [advisory_diagnostic("unsound", "RUSTSEC-2024-0429", "glib"), summary_entry(1)],
        1,
        "missing curve25519-dalek advisory on desktop",
        temporary,
    )
    require_failure(
        "desktop",
        make_report(2, [curve_finding()], {}),
        [
            advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
            summary_entry(1),
        ],
        1,
        "missing glib advisory on desktop",
        temporary,
    )

    extra_wasmer = copy.deepcopy(root_report)
    extra_wasmer["warnings"] = {"unsound": [warning_finding("RUSTSEC-2099-0001")]}
    require_failure(
        "root",
        extra_wasmer,
        [
            advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
            advisory_diagnostic("unsound", "RUSTSEC-2099-0001", "wasmer-derive"),
            summary_entry(2),
        ],
        1,
        "extra wasmer-derive advisory",
        temporary,
    )

    extra_curve = copy.deepcopy(root_report)
    second_curve = curve_finding()
    second_curve["advisory"]["id"] = "RUSTSEC-2099-0621"
    extra_curve["vulnerabilities"].append(second_curve)
    require_failure(
        "root",
        extra_curve,
        [
            advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
            advisory_diagnostic("vulnerability", "RUSTSEC-2099-0621", "curve25519-dalek"),
            summary_entry(2),
        ],
        1,
        "second curve25519-dalek advisory",
        temporary,
    )

    duplicate_curve = copy.deepcopy(root_report)
    duplicate_curve["vulnerabilities"].append(curve_finding())
    require_failure(
        "root",
        duplicate_curve,
        [
            advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
            advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"),
            summary_entry(2),
        ],
        1,
        "duplicate curve25519-dalek advisory",
        temporary,
    )

    suppressed_wasmer = copy.deepcopy(root_report)
    suppressed_wasmer["warnings"] = {
        "unmaintained": [warning_finding("RUSTSEC-2024-0436", kind="unmaintained")]
    }
    require_failure(
        "root",
        suppressed_wasmer,
        root_diags,
        1,
        "deny.toml-suppressed root package advisory",
        temporary,
    )

    suppressed_shadow_deny = temporary / "suppressed-shadow-deny.toml"
    suppressed_shadow_deny.write_text(
        policy_head
        + 'ignore = [{ id = "RUSTSEC-2026-0620", reason = "2026-11-29 test: remove later" }]\n'
    )
    suppressed_settings_report = copy.deepcopy(root_report)
    suppressed_settings_report["settings"]["ignore"] = ["RUSTSEC-2026-0620"]
    require_failure(
        "root",
        suppressed_settings_report,
        root_diags,
        1,
        "non-empty shadow policy ignore list",
        temporary,
        deny_override=suppressed_shadow_deny,
    )

    wrong_version = copy.deepcopy(root_report)
    wrong_version["vulnerabilities"][0]["package"]["version"] = "4.1.2"
    require_failure("root", wrong_version, root_diags, 1, "wrong curve25519-dalek version", temporary)

    wrong_source = copy.deepcopy(root_report)
    wrong_source["vulnerabilities"][0]["package"]["source"] = None
    require_failure("root", wrong_source, root_diags, 1, "non-registry curve25519-dalek source", temporary)

    wrong_advisory_pkg = copy.deepcopy(root_report)
    wrong_advisory_pkg["vulnerabilities"][0]["advisory"]["package"] = "ed25519-dalek"
    require_failure("root", wrong_advisory_pkg, root_diags, 1, "wrong advisory package name", temporary)

    unexpected_ghsa_alias = make_report(4, [curve_finding(aliases=["GHSA-2222-3333-4444"])], {})
    require_failure(
        "root",
        unexpected_ghsa_alias,
        root_diags,
        1,
        "unexpected GHSA alias on curve25519-dalek",
        temporary,
    )

    unexpected_cve_alias = make_report(4, [curve_finding(aliases=["CVE-2026-99999"])], {})
    require_failure(
        "root",
        unexpected_cve_alias,
        root_diags,
        1,
        "unexpected CVE alias on curve25519-dalek",
        temporary,
    )

    invalid_alias = make_report(4, [curve_finding(aliases=["not-an-alias"])], {})
    require_failure("root", invalid_alias, root_diags, 1, "malformed curve25519-dalek alias", temporary)

    wrong_glib_alias = copy.deepcopy(desktop_report)
    wrong_glib_alias["warnings"]["unsound"][0]["advisory"]["aliases"] = []
    require_failure("desktop", wrong_glib_alias, desktop_diags, 1, "missing glib alias", temporary)

    misclassified = make_report(
        4,
        [],
        {
            "unsound": [
                warning_finding(
                    "RUSTSEC-2026-0620",
                    package_name="curve25519-dalek",
                    version="4.1.3",
                    kind="unsound",
                    patched=[">=5.1.0"],
                    unaffected=["<1.1.0"],
                )
            ]
        },
    )
    require_failure(
        "root",
        misclassified,
        [advisory_diagnostic("unsound", "RUSTSEC-2026-0620", "curve25519-dalek"), summary_entry(1)],
        1,
        "curve25519-dalek vulnerability misclassified as warning",
        temporary,
    )

    unexpected_kind = copy.deepcopy(root_report)
    unexpected_kind["vulnerabilities"][0]["kind"] = "vulnerability"
    require_failure(
        "root",
        unexpected_kind,
        root_diags,
        1,
        "unexpected kind key on vulnerability entry",
        temporary,
    )

    non_null_info = copy.deepcopy(root_report)
    non_null_info["vulnerabilities"][0]["advisory"]["informational"] = "unsound"
    require_failure("root", non_null_info, root_diags, 1, "non-null vulnerability informational", temporary)

    drifted_versions = copy.deepcopy(root_report)
    drifted_versions["vulnerabilities"][0]["versions"]["patched"] = [">=4.1.4"]
    require_failure("root", drifted_versions, root_diags, 1, "drifted patched range", temporary)

    drifted_affected = make_report(
        4,
        [curve_finding(affected={"arch": ["x86_64"], "extra": []})],
        {},
    )
    require_failure("root", drifted_affected, root_diags, 1, "drifted affected object", temporary)

    wrong_count = copy.deepcopy(root_report)
    wrong_count["lockfile"]["dependency-count"] = 3
    require_failure("root", wrong_count, root_diags, 1, "drifted dependency count", temporary)

    report_shape = copy.deepcopy(root_report)
    report_shape["unexpected"] = True
    require_failure("root", report_shape, root_diags, 1, "report shape drift", temporary)

    bad_summary = summary_entry(1)
    bad_summary["fields"]["unexpected"] = True
    require_failure(
        "root",
        root_report,
        [advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"), bad_summary],
        1,
        "diagnostic shape drift",
        temporary,
    )

    non_advisory_diag = {
        "fields": {
            "code": "vulnerability",
            "graphs": [],
            "labels": [],
            "message": "fixture",
            "severity": "error",
        },
        "type": "diagnostic",
    }
    require_failure(
        "root",
        root_report,
        [non_advisory_diag, summary_entry(1)],
        1,
        "non-advisory error diagnostic",
        temporary,
    )

    require_failure(
        "root",
        root_report,
        [advisory_diagnostic("unsound", "RUSTSEC-2026-0620", "curve25519-dalek"), summary_entry(1)],
        1,
        "wrong error diagnostic code",
        temporary,
    )
    require_failure(
        "root",
        root_report,
        [advisory_diagnostic("vulnerability", "RUSTSEC-2099-0620", "curve25519-dalek"), summary_entry(1)],
        1,
        "wrong error diagnostic advisory id",
        temporary,
    )
    require_failure(
        "root",
        root_report,
        [advisory_diagnostic("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"), summary_entry(0)],
        1,
        "error accounting mismatch",
        temporary,
    )
    require_failure("root", root_report, root_diags, 0, "zero exit with expected finding", temporary)
    require_failure("root", root_report, root_diags, 2, "unexpected scanner exit", temporary)
PY
}

shadow_validation_fails_closed_when_curve25519_backport_is_mutated() {
    python3 - "$REPO_ROOT" <<'PY'
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile
import tomllib

repo_root = pathlib.Path(sys.argv[1])
registry_source = "registry+https://github.com/rust-lang/crates.io-index"

copied_files = (
    "scripts/ci/vendored-advisory-shadow.py",
    "scripts/ci/curve25519_backport.py",
    "Cargo.toml",
    "Cargo.lock",
    "desktop/src-tauri/Cargo.toml",
    "desktop/src-tauri/Cargo.lock",
    ".gitattributes",
    "deny.toml",
    "vendor/wasmer-derive/Cargo.toml",
    "vendor/wasmer-derive/PROVENANCE.md",
    "vendor/shared-buffer/Cargo.toml",
    "vendor/shared-buffer/ARC-PROVENANCE.md",
    "vendor/wasmer-compiler/Cargo.toml",
    "vendor/wasmer-compiler/ARC-PROVENANCE.md",
    "vendor/third_party/glib-0.18.5/Cargo.toml",
    "vendor/third_party/glib-0.18.5/ARC-PROVENANCE.md",
)


def curve_finding(aliases=None):
    return {
        "advisory": {
            "aliases": list(aliases) if aliases is not None else [],
            "categories": ["crypto-failure"],
            "collection": "crates",
            "cvss": None,
            "date": "2026-11-29",
            "description": "fixture",
            "expect-deleted": False,
            "id": "RUSTSEC-2026-0620",
            "informational": None,
            "keywords": [],
            "license": "CC0-1.0",
            "package": "curve25519-dalek",
            "references": [],
            "related": [],
            "source": None,
            "title": "fixture",
            "url": "https://github.com/dalek-cryptography/curve25519-dalek/issues/934",
            "withdrawn": None,
        },
        "affected": {"arch": ["x86_64"], "os": [], "functions": {}},
        "package": {
            "checksum": None,
            "dependencies": [],
            "name": "curve25519-dalek",
            "replace": None,
            "source": registry_source,
            "version": "4.1.3",
        },
        "versions": {"patched": [">=5.1.0"], "unaffected": ["<1.1.0"]},
    }


def glib_finding():
    return {
        "advisory": {
            "aliases": ["GHSA-wrw7-89jp-8q8g"],
            "categories": [],
            "collection": "crates",
            "cvss": None,
            "date": "2024-03-04",
            "description": "fixture",
            "expect-deleted": False,
            "id": "RUSTSEC-2024-0429",
            "informational": "unsound",
            "keywords": [],
            "license": "CC0-1.0",
            "package": "glib",
            "references": [],
            "related": [],
            "source": None,
            "title": "fixture",
            "url": "https://example.invalid/advisory",
            "withdrawn": None,
        },
        "affected": None,
        "kind": "unsound",
        "package": {
            "checksum": None,
            "dependencies": [],
            "name": "glib",
            "replace": None,
            "source": registry_source,
            "version": "0.18.5",
        },
        "versions": {"patched": [">=0.20.0"], "unaffected": ["<0.15.0"]},
    }


def diag(code, advisory_id, package_name):
    return {
        "fields": {
            "advisory": {"id": advisory_id, "package": package_name},
            "code": code,
            "graphs": [],
            "labels": [],
            "message": "fixture",
            "notes": [],
            "severity": "error",
        },
        "type": "diagnostic",
    }


def summary(errors):
    return {
        "fields": {"advisories": {"errors": errors, "helps": 0, "notes": 0, "warnings": 0}},
        "type": "summary",
    }


def run_helper(helper, *args):
    return subprocess.run(
        [sys.executable, str(helper), *map(str, args)],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )


with tempfile.TemporaryDirectory(prefix="arc-shadow-backport-mutation.") as temporary:
    temporary = pathlib.Path(temporary)
    temp_repo = temporary / "repo"
    for relative in copied_files:
        destination = temp_repo / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(repo_root / relative, destination)
    shutil.copytree(
        repo_root / "vendor/third_party/curve25519-dalek-4.1.3",
        temp_repo / "vendor/third_party/curve25519-dalek-4.1.3",
        symlinks=True,
    )

    temp_helper = temp_repo / "scripts/ci/vendored-advisory-shadow.py"
    shadow_deny = temporary / "shadow-deny.toml"
    policy = run_helper(temp_helper, "write-policy", temp_repo / "deny.toml", shadow_deny)
    if policy.returncode != 0:
        raise SystemExit(f"clean copy write-policy failed: {policy.stdout}")

    root_specs = (
        ("wasmer-derive", "6.1.0", "vendor/wasmer-derive/Cargo.toml"),
        ("shared-buffer", "0.1.4", "vendor/shared-buffer/Cargo.toml"),
        ("wasmer-compiler", "6.1.0", "vendor/wasmer-compiler/Cargo.toml"),
        ("curve25519-dalek", "4.1.3", "vendor/third_party/curve25519-dalek-4.1.3/Cargo.toml"),
    )
    parent_id = "path+file:///temp/arc-node#0.8.28"
    metadata = {
        "packages": [
            {
                "name": name,
                "version": version,
                "id": f"path+file:///temp/{name}#{name}@{version}",
                "source": None,
                "checksum": None,
                "manifest_path": str(temp_repo / manifest_rel),
            }
            for name, version, manifest_rel in root_specs
        ],
        "resolve": {
            "root": parent_id,
            "nodes": [
                {"id": f"path+file:///temp/{name}#{name}@{version}", "deps": []}
                for name, version, _ in root_specs
            ]
            + [
                {
                    "id": parent_id,
                    "deps": [
                        {
                            "name": name,
                            "pkg": f"path+file:///temp/{name}#{name}@{version}",
                            "dep_kinds": [{"kind": None, "target": None}],
                        }
                        for name, version, _ in root_specs
                    ],
                }
            ],
        },
        "workspace_members": [parent_id],
    }
    actual_meta = temporary / "actual.json"
    shadow_meta = temporary / "shadow.json"
    actual_meta.write_text(json.dumps(metadata))

    root_report = temporary / "root-report.jsonl"
    root_report.write_text(
        json.dumps(
            {
                "lockfile": {"dependency-count": 4},
                "settings": {
                    "ignore": [],
                    "informational_warnings": ["notice", "unmaintained", "unsound"],
                    "severity": None,
                    "target_arch": [],
                    "target_os": [],
                },
                "vulnerabilities": [curve_finding()],
                "warnings": {},
            }
        )
        + "\n"
    )
    root_diags = temporary / "root-diags.jsonl"
    root_diags.write_text(
        json.dumps(diag("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"))
        + "\n"
        + json.dumps(summary(1))
        + "\n"
    )

    desktop_report = temporary / "desktop-report.jsonl"
    desktop_report.write_text(
        json.dumps(
            {
                "lockfile": {"dependency-count": 2},
                "settings": {
                    "ignore": [],
                    "informational_warnings": ["notice", "unmaintained", "unsound"],
                    "severity": None,
                    "target_arch": [],
                    "target_os": [],
                },
                "vulnerabilities": [curve_finding()],
                "warnings": {"unsound": [glib_finding()]},
            }
        )
        + "\n"
    )
    desktop_diags = temporary / "desktop-diags.jsonl"
    desktop_diags.write_text(
        json.dumps(diag("unsound", "RUSTSEC-2024-0429", "glib"))
        + "\n"
        + json.dumps(diag("vulnerability", "RUSTSEC-2026-0620", "curve25519-dalek"))
        + "\n"
        + json.dumps(summary(2))
        + "\n"
    )

    for label, args in (
        ("clean copy rewrite-metadata root", ("rewrite-metadata", "root", actual_meta, shadow_meta)),
        (
            "clean copy verify-report root",
            ("verify-report", "root", root_report, root_diags, shadow_deny, 1),
        ),
        (
            "clean copy verify-report desktop",
            ("verify-report", "desktop", desktop_report, desktop_diags, shadow_deny, 1),
        ),
    ):
        result = run_helper(temp_helper, *args)
        if result.returncode != 0:
            raise SystemExit(f"{label} failed: {result.stdout}")

    field_path = temp_repo / "vendor/third_party/curve25519-dalek-4.1.3/src/backend/vector/ifma/field.rs"
    original_field = field_path.read_bytes()
    reverted_field = original_field.replace(
        b"        let lo = u64x4::splat(72057594037927328u64);\n",
        b"        let lo = u64x4::splat(36028797018963664u64);\n",
        1,
    )
    if reverted_field == original_field:
        raise SystemExit("failed to mutate vendored IFMA field.rs in disposable copy")
    field_path.write_bytes(reverted_field)

    for label, args in (
        ("mutated backport rewrite-metadata root", ("rewrite-metadata", "root", actual_meta, shadow_meta)),
        (
            "mutated backport verify-report root",
            ("verify-report", "root", root_report, root_diags, shadow_deny, 1),
        ),
        (
            "mutated backport verify-report desktop",
            ("verify-report", "desktop", desktop_report, desktop_diags, shadow_deny, 1),
        ),
    ):
        result = run_helper(temp_helper, *args)
        if result.returncode == 0 or "curve25519 backport validation failed" not in result.stdout:
            raise SystemExit(f"{label} did not fail closed on mutated backport: {result.stdout}")

    field_path.write_bytes(original_field)

    deny_file = temp_repo / "deny.toml"
    original_deny = deny_file.read_text()

    deny_file.write_text(
        original_deny
        + '\n[[advisories.ignore]]\nid = "RUSTSEC-2026-0620"\n'
        + 'reason = "2026-11-29 test: remove later"\n'
    )
    tomllib.loads(deny_file.read_text())
    curve_suppressed_policy = run_helper(
        temp_helper,
        "write-policy",
        deny_file,
        temporary / "suppressed-curve-shadow-deny.toml",
    )
    if (
        curve_suppressed_policy.returncode == 0
        or "must not suppress reviewed backport advisories" not in curve_suppressed_policy.stdout
    ):
        raise SystemExit(
            f"write-policy did not reject deny.toml suppression of RUSTSEC-2026-0620: "
            f"{curve_suppressed_policy.stdout}"
        )
    curve_suppressed_verify = run_helper(
        temp_helper,
        "verify-report",
        "root",
        root_report,
        root_diags,
        shadow_deny,
        1,
    )
    if (
        curve_suppressed_verify.returncode == 0
        or "deny.toml must not ignore RUSTSEC-2026-0620" not in curve_suppressed_verify.stdout
    ):
        raise SystemExit(
            f"verify-report did not fail closed on deny.toml suppression of RUSTSEC-2026-0620: "
            f"{curve_suppressed_verify.stdout}"
        )

    deny_file.write_text(
        original_deny
        + '\n[[advisories.ignore]]\nid = "GHSA-wrw7-89jp-8q8g"\n'
        + 'reason = "2026-11-29 test: remove later"\n'
    )
    tomllib.loads(deny_file.read_text())
    glib_alias_suppressed_verify = run_helper(
        temp_helper,
        "verify-report",
        "desktop",
        desktop_report,
        desktop_diags,
        shadow_deny,
        1,
    )
    if (
        glib_alias_suppressed_verify.returncode == 0
        or "hidden by deny.toml" not in glib_alias_suppressed_verify.stdout
    ):
        raise SystemExit(
            f"verify-report did not fail closed on deny.toml suppression of glib alias: "
            f"{glib_alias_suppressed_verify.stdout}"
        )
PY
}

runner_wires_root_and_desktop_shadow_profiles_once() {
    python3 - "$CARGO_DENY_RUNNER" "$RELEASE_TEST_RUNNER" <<'PY'
import pathlib
import sys

deny_runner_path, release_runner_path = map(pathlib.Path, sys.argv[1:])
deny_runner = deny_runner_path.read_text()
release_runner = release_runner_path.read_text()

required_once = (
    'SHADOW_HELPER="$SCRIPT_DIR/vendored-advisory-shadow.py"',
    'SHADOW_PROFILE=root',
    'SHADOW_PROFILE=desktop',
    'python3 "$SHADOW_HELPER" rewrite-metadata',
    'python3 "$SHADOW_HELPER" write-policy',
    'python3 "$SHADOW_HELPER" verify-report',
    '--metadata-path "$SHADOW_METADATA"',
    'check --audit-compatible-output advisories',
)
for value in required_once:
    if deny_runner.count(value) != 1:
        raise SystemExit(f"cargo-deny registry-shadow wiring drifted: {value}")
if "vendored-glib-advisory-shadow.py" in deny_runner:
    raise SystemExit("cargo-deny runner retained the partial glib-only helper")
if deny_runner.count('--offline') != 2:
    raise SystemExit("metadata and registry-shadow scans must reuse the refreshed live database")
if "--allow" in deny_runner or " -A " in deny_runner:
    raise SystemExit("cargo-deny registry-shadow runner broadly allows findings")

entry = '"$TEST_DIR/vendored_advisory_shadow_contract_test.sh"'
if release_runner.count(entry) != 1:
    raise SystemExit("release runner must invoke the vendored advisory contract exactly once")
PY
}

run_test 'live root metadata shadows exactly four provenance-pinned reachable packages' \
    live_root_metadata_shadows_exact_reachable_registry_identities
run_test 'root metadata rewrite rejects missing, extra, unreachable, and collided packages' \
    root_metadata_rewrite_rejects_missing_extra_and_unreachable_patches
run_test 'shadow reports verify reviewed backports and fail closed on drift or new findings' \
    shadow_reports_verify_reviewed_backports_and_fail_closed
run_test 'shadow validation fails closed when the curve25519 backport or policy is mutated' \
    shadow_validation_fails_closed_when_curve25519_backport_is_mutated
run_test 'cargo-deny runner wires root and desktop advisory shadows exactly once' \
    runner_wires_root_and_desktop_shadow_profiles_once

finish_tests
