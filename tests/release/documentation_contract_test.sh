#!/usr/bin/env bash
set -uo pipefail

TEST_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH='' cd -- "$TEST_DIR/../.." && pwd)"
# shellcheck source=/dev/null
. "$TEST_DIR/helpers/testlib.sh"

README="$REPO_ROOT/README.md"
CHANGELOG="$REPO_ROOT/CHANGELOG.md"
HEADLESS="$REPO_ROOT/docs/HEADLESS_INSTALL.md"
WALKTHROUGH="$REPO_ROOT/docs/COMMUNITY-NODE-WALKTHROUGH.md"
SCRIPTS_README="$REPO_ROOT/scripts/README.md"
ROLLOUT="$REPO_ROOT/docs/VALIDATOR-FLEET-ROLLOUT.md"
RECOVERY_README="$REPO_ROOT/scripts/recovery/README.md"
OWNER_EMERGENCY_HELPER="$REPO_ROOT/scripts/recovery/owner-emergency-recovery.py"
OWNER_EMERGENCY_SCHEMA="$REPO_ROOT/scripts/recovery/owner-emergency-recovery.schema.json"
OWNER_EMERGENCY_WORKFLOW="$REPO_ROOT/.github/workflows/owner-emergency-recovery-approval.yml"
ARCHIVE_TOOL="$REPO_ROOT/scripts/recovery/archive-fleet-to-drive.sh"
DRIVE_PREFREEZE_GATE="$REPO_ROOT/scripts/recovery/verify-drive-prefreeze.sh"
DRIVE_IDENTITY_HELPER="$REPO_ROOT/scripts/recovery/drive-account-identity.py"
DRIVE_PREFREEZE_TEST="$REPO_ROOT/tests/release/drive_prefreeze_gate_test.sh"
CANARY_RUNBOOK="$REPO_ROOT/docs/MACOS-PRETAG-COMMUNITY-CANARY.md"
CANARY_HELPER="$REPO_ROOT/scripts/release/macos-community-canary.py"
VAULT_HELPER="$REPO_ROOT/scripts/release/restore-validator-vault.py"
CUTOVER_HANDOFF_HELPER="$REPO_ROOT/scripts/release/create-cutover-handoff-commit.py"
PUBLIC_TRUTH_HELPER="$REPO_ROOT/scripts/release/build-postrelease-public-truth.py"
PRODUCTION_RECOVERY_AUDIT="$REPO_ROOT/docs/PRODUCTION-RECOVERY-AUDIT-2026-08-26.md"
GETTING_STARTED="$REPO_ROOT/docs/GETTING_STARTED.md"
STATUS_DOC="$REPO_ROOT/docs/STATUS.md"
ANNOUNCEMENT="$REPO_ROOT/docs/ANNOUNCEMENT.md"
DEMO_RUNBOOK="$REPO_ROOT/docs/DEMO-RUNBOOK.md"
SESSION_HANDOFF="$REPO_ROOT/docs/SESSION_HANDOFF.md"
DESKTOP_README="$REPO_ROOT/desktop/README.md"
DESKTOP_FIRST_RUN="$REPO_ROOT/desktop/FIRST-RUN.md"
DESKTOP_CANONICAL="$REPO_ROOT/desktop/DESKTOP_CANONICAL.md"
DESKTOP_DISTRIBUTION="$REPO_ROOT/desktop/DISTRIBUTION.md"
DESKTOP_GAPS="$REPO_ROOT/desktop/PRODUCTION_GAPS.md"
CLAUDE_GUIDE="$REPO_ROOT/CLAUDE.md"
RELEASE_WORKFLOW="$REPO_ROOT/.github/workflows/release.yml"
LEGACY_BRIDGE_GUIDE="$REPO_ROOT/docs/LEGACY-BRIDGE.md"
LEGACY_BRIDGE_WORKFLOW="$REPO_ROOT/.github/workflows/legacy-bridge.yml"
LEGACY_BRIDGE_PINS="$REPO_ROOT/crates/arc-legacy-bridge/pins/active.json"
LEGACY_BRIDGE_V0715_FIXTURE="$REPO_ROOT/tests/legacy-bridge/previous-release-v0715.json"
LEGACY_BRIDGE_V0715_SCENARIO="$REPO_ROOT/tests/legacy-bridge/headless-v0715-upgrade-scenario.sh"
PUBLISHED_VERSION=0.8.32
PUBLISHED_DATE=2026-12-02
PUBLISHED_TIMESTAMP=2026-12-02T06:02:29Z
PUBLISHED_COMMIT=72d09e128bda379d91c75d6d70980eba13d34bab
PUBLISHED_BINARY_SHA256=0ffef56354abc2dcdb4bfe0dda8c27a95a9d7d6488f8fca78faf603c169340a3
PUBLISHED_PREFLIGHT_RUN=46758791889/1
PUBLISHED_HANDOFF_RUN=46809049738/1
PUBLISHED_HANDOFF_ARTIFACT=15570247819
PUBLISHED_HANDOFF_DIGEST=sha256:5f767ba0027af1d5ddd845f05ca5b708aa9c276fcbc27901b0da24fd49ec4d34
PUBLISHED_RELEASE_RUN=46809556914/1
PUBLISHED_EXPECTED_TAG_PUSH_FAIL_RUN=46809525551
PUBLISHED_RELEASE_ID=465880401
PUBLISHED_MANIFEST_SHA256=86c109d975a96e29ac1e43cc0170eb504618914edd614483474e7fc602449c53
PUBLISHED_MANIFEST_SIG_SHA256=ecf4b5fd359ca69789e3e216b531ed2132e55be722b80b883016e446fbe824ff
PUBLISHED_ATTESTATION_SHA256=093daf086cd600ed5afedd909a9c4164980341718256cdd2862be10210e54d0b
PUBLISHED_INSTALLER_SHA256=dad2d2499dc707ee15bb578d6cad7ace68ba3fc9d56fe8ac7ef7a7e09d361e44
PUBLISHED_RELEASE_PROFILE=existing-recovered-chain-update-v1
PRIOR_PUBLISHED_VERSION=0.8.29
PRIOR_PUBLISHED_COMMIT=380d83ca34a433da9775ff427afc8311229a21d4
PRIOR_PUBLISHED_RELEASE_PROFILE=desktop-update-existing-validators-v1
HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION=0.8.26
HISTORICAL_PREPARATION_SNAPSHOT_DATE=2026-12-01
PUBLISHED_LEGACY_BRIDGE_VERSION=0.7.15
PUBLISHED_LEGACY_BRIDGE_RELEASE_ID=463811451
CANDIDATE_LEGACY_BRIDGE_VERSION=0.7.16
PRIOR_UNPUBLISHED_TAG_VERSION=0.8.30
PRIOR_UNPUBLISHED_TAG_COMMIT=d7752d719dc4c4678ffc6b39f3c46adb23c352be
PRIOR_BLOCKED_PUBLICATION_RUN=46677060581
PRIOR_BLOCKED_PUBLICATION_ADVISORY=GHSA-ghv9-86vm-4v8m
HISTORICAL_UNPUBLISHED_V0831_VERSION=0.8.31
HISTORICAL_UNPUBLISHED_V0831_COMMIT=08b2a272e130c4c96ee00332c6e797e74dca21c0
HISTORICAL_UNPUBLISHED_V0831_BINARY_SHA256=62cb44b2bf6fb5ec6f35db28995349652616f24482bb0092e57a7f674708d6a9
HISTORICAL_BLOCKED_PUBLICATION_RUN=46745638867/1
HISTORICAL_BLOCKED_PUBLICATION_JOB=142994948004
HISTORICAL_BLOCKED_PUBLICATION_HIGH_ADVISORY=GHSA-cf2h-pxjq-68xw
HISTORICAL_BLOCKED_PUBLICATION_MODERATE_ADVISORY=GHSA-c859-jr93-m5j4
HISTORICAL_EXPECTED_TAG_PUSH_FAIL_RUN=46745623678

require_literal() {
    local file="$1" literal="$2" message="$3"
    grep -Fq -- "$literal" "$file" || {
        printf '%s: %s\n' "$message" "$literal"
        return 1
    }
}

normalize_markdown_prose() {
    sed -E 's/^([[:space:]]*>[[:space:]]?)+//' | tr -s '[:space:]' ' '
}

require_normalized_literal() {
    local file="$1" literal="$2" message="$3"
    normalize_markdown_prose < "$file" | grep -Fq -- "$literal" || {
        printf '%s: %s\n' "$message" "$literal"
        return 1
    }
}

require_normalized_text_literal() {
    local text="$1" literal="$2" message="$3"
    printf '%s\n' "$text" | normalize_markdown_prose | grep -Fq -- "$literal" || {
        printf '%s: %s\n' "$message" "$literal"
        return 1
    }
}

first_literal_line() {
    local file="$1" literal="$2"
    grep -nF -- "$literal" "$file" | head -n 1 | cut -d: -f1
}

extract_changelog_current_section() {
    local file="$1"
    awk -v stop="## v$PUBLISHED_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)" '
        $0 == stop { exit }
        { print }
    ' "$file"
}

published_legacy_bridge_status_is_consistent() {
    local candidate_line published_line literal fixture_file
    require_literal "$LEGACY_BRIDGE_GUIDE" "## Candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION (unpublished; pins v$PUBLISHED_VERSION)" \
        'legacy bridge guide must place the unpublished v0.7.16 candidate heading above published v0.7.15' || return 1
    require_literal "$LEGACY_BRIDGE_GUIDE" "## Published v$PUBLISHED_LEGACY_BRIDGE_VERSION" \
        'legacy bridge guide must preserve the qualified published global Latest v0.7.15 bridge' || return 1
    candidate_line="$(first_literal_line "$LEGACY_BRIDGE_GUIDE" "## Candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION (unpublished; pins v$PUBLISHED_VERSION)")"
    published_line="$(first_literal_line "$LEGACY_BRIDGE_GUIDE" "## Published v$PUBLISHED_LEGACY_BRIDGE_VERSION")"
    if [ -z "$candidate_line" ] || [ -z "$published_line" ] || [ "$candidate_line" -ge "$published_line" ]; then
        printf 'legacy bridge guide must place candidate v%s ahead of published v%s\n' \
            "$CANDIDATE_LEGACY_BRIDGE_VERSION" "$PUBLISHED_LEGACY_BRIDGE_VERSION"
        return 1
    fi
    for literal in \
        "Candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION is **not yet qualified, published, or GitHub's global \`Latest\`**." \
        "GitHub's global \`Latest\` remains published v$PUBLISHED_LEGACY_BRIDGE_VERSION (release ID \`$PUBLISHED_LEGACY_BRIDGE_RELEASE_ID\`, 7 assets" \
        "still pins published v$PRIOR_PUBLISHED_VERSION" \
        "$PUBLISHED_COMMIT" \
        "$PUBLISHED_RELEASE_ID" \
        "$PUBLISHED_MANIFEST_SHA256" \
        "$PUBLISHED_MANIFEST_SIG_SHA256" \
        "$PUBLISHED_BINARY_SHA256" \
        'tests/legacy-bridge/previous-release-v0715.json' \
        'arc.legacy-bridge.previous-release.v2' \
        'tests/legacy-bridge/headless-v0715-upgrade-scenario.sh' \
        'previous-bridge-v0715' \
        'published-canary-v0715-linux' \
        'published-canary-linux' \
        'crates/arc-legacy-bridge/fixtures/v0.8.29/' \
        'HISTORICAL_V0829_*' \
        "None of v$CANDIDATE_LEGACY_BRIDGE_VERSION's release gates have passed yet." \
        "apply to published v$PUBLISHED_LEGACY_BRIDGE_VERSION only and do not qualify candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION"
    do
        require_normalized_literal "$LEGACY_BRIDGE_GUIDE" "$literal" \
            'legacy bridge guide omits a required candidate v0.7.16 or published v0.7.15 boundary' || return 1
    done

    require_literal "$REPO_ROOT/AGENTS.md" "The separate legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION was published" \
        'agent guide must identify the qualified published bridge' || return 1
    for literal in \
        "remains GitHub's global Latest and still pins the immutable, owner-signed v$PRIOR_PUBLISHED_VERSION node release" \
        "The next legacy bridge candidate checked in on this branch is v$CANDIDATE_LEGACY_BRIDGE_VERSION" \
        "Candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION is not yet qualified, published, or global Latest" \
        'previous-bridge-v0715' \
        'published-canary-v0715-linux' \
        'published-canary-linux' \
        'HISTORICAL_V0829_*' \
        "apply only to published v$PUBLISHED_LEGACY_BRIDGE_VERSION and do not qualify candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION"
    do
        require_normalized_literal "$REPO_ROOT/AGENTS.md" "$literal" \
            'agent guide omits a required legacy bridge candidate or published boundary' || return 1
    done
    if tr -s '[:space:]' ' ' < "$REPO_ROOT/AGENTS.md" \
        | grep -E "unpublished automatic-activation candidate|v$PUBLISHED_LEGACY_BRIDGE_VERSION (legacy bridge |bridge )?(is|remains) (still )?(not published|unpublished)|unpublished (legacy bridge |bridge )?v$PUBLISHED_LEGACY_BRIDGE_VERSION" >/dev/null; then
        printf 'Update the agent guide after bridge publication; remove stale unpublished v%s claims.\n' \
            "$PUBLISHED_LEGACY_BRIDGE_VERSION"
        return 1
    fi

    test -f "$LEGACY_BRIDGE_PINS" || {
        printf 'legacy bridge active pins file is missing: %s\n' "$LEGACY_BRIDGE_PINS"
        return 1
    }
    test -f "$LEGACY_BRIDGE_V0715_FIXTURE" || {
        printf 'legacy bridge direct v0.7.15 fixture is missing: %s\n' "$LEGACY_BRIDGE_V0715_FIXTURE"
        return 1
    }
    test -f "$LEGACY_BRIDGE_V0715_SCENARIO" || {
        printf 'legacy bridge direct v0.7.15 upgrade scenario is missing: %s\n' "$LEGACY_BRIDGE_V0715_SCENARIO"
        return 1
    }
    for fixture_file in \
        "$REPO_ROOT/crates/arc-legacy-bridge/fixtures/v$PUBLISHED_VERSION/SHA256SUMS" \
        "$REPO_ROOT/crates/arc-legacy-bridge/fixtures/v$PUBLISHED_VERSION/SHA256SUMS.sig" \
        "$REPO_ROOT/crates/arc-legacy-bridge/fixtures/v$PRIOR_PUBLISHED_VERSION/SHA256SUMS" \
        "$REPO_ROOT/crates/arc-legacy-bridge/fixtures/v$PRIOR_PUBLISHED_VERSION/SHA256SUMS.sig"
    do
        test -f "$fixture_file" || {
            printf 'required legacy bridge signed manifest fixture is missing: %s\n' "$fixture_file"
            return 1
        }
    done
    python3 - \
        "$LEGACY_BRIDGE_PINS" \
        "$LEGACY_BRIDGE_V0715_FIXTURE" \
        "$CANDIDATE_LEGACY_BRIDGE_VERSION" \
        "$PUBLISHED_VERSION" \
        "$PUBLISHED_COMMIT" \
        "$PUBLISHED_MANIFEST_SHA256" \
        "$PUBLISHED_MANIFEST_SIG_SHA256" \
        "$PUBLISHED_BINARY_SHA256" \
        "$PUBLISHED_LEGACY_BRIDGE_VERSION" \
        "$PRIOR_PUBLISHED_VERSION" \
        "$PRIOR_PUBLISHED_COMMIT" <<'PY' || return 1
import json
import pathlib
import sys

(
    pins_path,
    fixture_path,
    cand_bridge,
    pub_modern,
    pub_commit,
    pub_manifest_sha,
    pub_sig_sha,
    pub_linux_sha,
    pub_bridge,
    prior_modern,
    prior_commit,
) = sys.argv[1:]

pins = json.loads(pathlib.Path(pins_path).read_text(encoding="utf-8"))
assert pins["schema"] == "arc.legacy-bridge.pins.v1", pins["schema"]
assert pins["bridge_version"] == cand_bridge, pins["bridge_version"]
rel = pins["node_release"]
assert rel["version"] == pub_modern, rel["version"]
assert rel["tag"] == f"v{pub_modern}", rel["tag"]
assert rel["commit"] == pub_commit, rel["commit"]
assert rel["manifest"]["sha256"] == pub_manifest_sha, rel["manifest"]
assert rel["manifest_signature"]["sha256"] == pub_sig_sha, rel["manifest_signature"]
assert rel["assets"]["arc-node-linux-x86_64"]["sha256"] == pub_linux_sha, rel["assets"]["arc-node-linux-x86_64"]

fixture = json.loads(pathlib.Path(fixture_path).read_text(encoding="utf-8"))
assert fixture["schema"] == "arc.legacy-bridge.previous-release.v2", fixture["schema"]
assert fixture["bridge_tag"] == f"v{pub_bridge}", fixture["bridge_tag"]
assert fixture["node_tag"] == f"v{prior_modern}", fixture["node_tag"]
assert fixture["node_commit"] == prior_commit, fixture["node_commit"]
PY
    for literal in \
        'scenario: [fresh, previous-bridge, previous-bridge-v0715]' \
        'published-canary-linux:' \
        'published-canary-v0715-linux:' \
        'ARC_BRIDGE_ACCEPTANCE_SCENARIO: previous-bridge' \
        'ARC_BRIDGE_ACCEPTANCE_SCENARIO: previous-bridge-v0715'
    do
        require_literal "$LEGACY_BRIDGE_WORKFLOW" "$literal" \
            'legacy bridge workflow omits required dual historical/direct v0.7.15 acceptance or canary job' || return 1
    done
}

contains_hardware_evidence_boundary() {
    tr -s '[:space:]' ' ' \
        | grep -E 'no validated minimum-RAM claim|not established a minimum-RAM figure|does not establish a minimum-RAM' \
            >/dev/null
}

hardware_evidence_boundary_accepts_wrapped_prose() {
    local text
    for text in \
        'There is no validated\n  minimum-RAM claim.' \
        'The release has not established a minimum-RAM\n  figure.' \
        'This release does not establish\n  a minimum-RAM threshold.'
    do
        printf '%b\n' "$text" | contains_hardware_evidence_boundary || {
            printf 'Normalize prose whitespace before checking the hardware evidence boundary.\n'
            return 1
        }
    done
}

hardware_evidence_boundary_rejects_unsupported_claims() {
    local text
    for text in \
        'The release has established a minimum-RAM figure.' \
        'The minimum-RAM requirement is 16 GB.' \
        ''
    do
        if printf '%s\n' "$text" | contains_hardware_evidence_boundary; then
            printf 'Require an explicit unvalidated hardware boundary; do not accept a positive minimum-RAM claim.\n'
            return 1
        fi
    done
}

contains_stale_current_status_claim() {
    python3 -c '
import re, sys

baseline = re.escape(sys.argv[1])
prior_pub = re.escape(sys.argv[2])
unpub30 = re.escape(sys.argv[3])
unpub31 = re.escape(sys.argv[4])
pub = re.escape(sys.argv[5])
cand_bridge = re.escape(sys.argv[6])
stale_live = f"(?:{baseline}|{prior_pub}|{unpub30}|{unpub31})"
stale_cand = f"(?:{prior_pub}|{unpub30}|{unpub31}|{pub})"
lines = [re.sub(r"^(?:\s*>\s?)+", "", line) for line in sys.stdin.read().splitlines()]
text = re.sub(r"\s+", " ", " ".join(lines)).strip()
patterns = [
    rf"(?<!\bno )\bvalidators remain on v?{stale_live}\b",
    rf"(?<!\bno )\bvalidator fleet remains on v?{stale_live}\b",
    rf"(?<!\bno )\blive validators (?:are |still )?(?:on|run|running) (?:deployed-but-unpublished )?v?{stale_live}\b",
    rf"\bcurrent (?:live )?(?:validator )?fleet (?:is |runs |remains )?v?{stale_live}\b",
    rf"\bkeeps the actual validator baseline at v?{stale_live}\b",
    rf"\b(?:dated|current) live validator deployment at v?{stale_live}\b",
    rf"(?<!\bno )\bv?{stale_live}\s+is\s+(?:still\s+)?deployed\s+on\s+the\s+(?:six\s+)?(?:live\s+)?validators\b",
    rf"\bchecked-in candidate is v?{stale_cand}\b",
    rf"\bv?{prior_pub}\s+(?:remains|is)\s+the\s+(?:current|latest)\s+published\s+(?:modern\s+)?release\b",
    rf"\blatest\s+published\s+modern\s+release\s+(?:is|remains)\s+v?{prior_pub}\b",
    rf"\bpublished\s+(?:modern\s+)?(?:release|update)(?::\*{{0,2}}\s*|\*{{0,2}}:\s*|\s+(?:is|remains)\s+)v?{prior_pub}\b",
    rf"\bkeep\s+(?:install\s+commands|desktop\s+downloads)\s+pinned\s+to\s+(?:published\s+)?v?{prior_pub}\b",
    rf"\b(?:candidate\s+)?v?{pub}\s+(?:is|remains)\s+(?:still\s+)?(?:not\s+published|unpublished|unsigned|undeployed)\b",
    rf"\bno\s+v?{pub}\s+release\s+(?:was|has\s+been)\s+published\b",
    rf"\blegacy\s+bridge\s+v?{cand_bridge}\s+has\s+not\s+been\s+repinned\b",
    rf"raw\.githubusercontent\.com/FerrumVir/arc-chain/v{prior_pub}/install\.sh",
    rf"releases/(?:tag|download)/v{prior_pub}\b",
    rf"(?<!\S)--version\s+{prior_pub}\b",
    rf"##\s+v{prior_pub}\s+release status",
    r"two ready partial workers|five eligible whole workers, and one relay|1796158474\.6879742|8 registered identities \(5 eligible whole workers|1 ready partial worker covering only range",
]
sys.exit(0 if any(re.search(pattern, text, re.IGNORECASE) for pattern in patterns) else 1)
' \
        "$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION" \
        "$PRIOR_PUBLISHED_VERSION" \
        "$PRIOR_UNPUBLISHED_TAG_VERSION" \
        "$HISTORICAL_UNPUBLISHED_V0831_VERSION" \
        "$PUBLISHED_VERSION" \
        "$CANDIDATE_LEGACY_BRIDGE_VERSION"
}

contains_unpublished_release_conflation() {
    python3 -c '
import re, sys

unpub30 = re.escape(sys.argv[1])
unpub31 = re.escape(sys.argv[2])
pub = re.escape(sys.argv[3])
pub_bridge = re.escape(sys.argv[4])
cand_bridge = re.escape(sys.argv[5])
pub_profile = re.escape(sys.argv[6])
unpub_modern = f"(?:{unpub30}|{unpub31})"
not_pinned_by_pub_bridge = f"(?:{unpub30}|{unpub31}|{pub})"
lines = [re.sub(r"^(?:\s*>\s?)+", "", line) for line in sys.stdin.read().splitlines()]
text = re.sub(r"\s+", " ", " ".join(lines)).strip()
patterns = [
    rf"raw\.githubusercontent\.com/FerrumVir/arc-chain/v{unpub_modern}/install\.sh",
    rf"releases/(?:tag|download)/v{unpub_modern}\b",
    rf"(?<!\S)--version\s+{unpub_modern}\b",
    rf"##\s+v{unpub_modern}\s+release status",
    rf"(?<!\bnot )(?<!\bnever )\b(?:published|released)\s+v?{unpub_modern}\b",
    rf"(?<!\bnot )\bpublished\s+(?:modern\s+)?(?:release|update)(?::\*{{0,2}}\s*|\*{{0,2}}:\s*|\s+(?:is|remains)\s+)v?{unpub_modern}\b",
    rf"(?<!\bno )(?<!\bnot )(?<!\bnever )\bv?{unpub_modern}\s+(?:release\s+)?(?:is|was)\s+(?:the\s+)?(?:(?:current|latest)\s+)?(?:published|released)\b",
    rf"(?<!\bno )\bv?{unpub_modern}\s+has\s+been\s+(?:published|released)\b",
    rf"\bv?{unpub_modern}\s+ships\s+under\b",
    rf"\b(?:legacy\s+bridge\s+)?v?{pub_bridge}\s+(?:now\s+|still\s+|already\s+)?pins\s+(?:published\s+)?v?{not_pinned_by_pub_bridge}\b",
    rf"releases/(?:tag|download)/v{cand_bridge}\b",
    rf"##\s+Published\s+v{cand_bridge}\b",
    rf"(?<!\bnot )(?<!\bnever )\b(?:published|released|qualified|promoted)\s+(?:legacy\s+bridge\s+|bridge\s+)?v?{cand_bridge}\b",
    rf"(?<!\bno )(?<!\bnot )(?<!\bnever )\b(?:legacy\s+bridge\s+|bridge\s+|candidate\s+)?v?{cand_bridge}\s+(?:legacy\s+bridge\s+|bridge\s+|candidate\s+)?(?:is|was|has\s+been)\s+(?:now\s+)?(?:the\s+)?(?:(?:current|global|new)\s+)?`?(?:published|released|qualified|promoted|latest)`?\b",
    rf"\bglobal\s+`?latest`?\s+(?:is|became|moved\s+to)\s+(?:legacy\s+bridge\s+)?v?{cand_bridge}\b",
    rf"\bv?{cand_bridge}\s+(?:passed|completed)\s+(?:native\s+qualification|published(?:-asset)?\s+canar(?:y|ies)|both\s+(?:published\s+)?canaries)\b",
    rf"(?<!\bnot )(?<!\bnever )\bv?{pub}\s+(?:is|was)\s+(?:marked|promoted\s+to)\s+(?:github\x27s\s+)?(?:global\s+)?`?latest`?\b",
    rf"\b(?:v?{pub}|{pub_profile})\s+(?:authorizes|enables|permits)\s+legacy\s+v?0\.7\s+migration\b",
    r"(?<!\bno )(?<!\bnot )(?<!\bnever )(?<!\bwithout )\b(?:proves|establishes|demonstrates|confirms|reaches|reached)\s+(?:complete\s+six-range\s+community\s+coverage|100\s+(?:active|online|independent)\s+operators|live\s+fleet\s+(?:adoption|uptake))\b",
    r"\b(?:complete|full)\s+six-range\s+community\s+(?:pipeline|coverage)\s+(?:is|was)\s+(?:live|active|ready|achieved)\b",
    r"\b100\s+(?:active|online|independent)\s+operators\s+(?:are|were)\s+(?:online|active|connected|proven)\b",
]
sys.exit(0 if any(re.search(pattern, text, re.IGNORECASE) for pattern in patterns) else 1)
' \
        "$PRIOR_UNPUBLISHED_TAG_VERSION" \
        "$HISTORICAL_UNPUBLISHED_V0831_VERSION" \
        "$PUBLISHED_VERSION" \
        "$PUBLISHED_LEGACY_BRIDGE_VERSION" \
        "$CANDIDATE_LEGACY_BRIDGE_VERSION" \
        "$PUBLISHED_RELEASE_PROFILE"
}

release_status_guards_reject_stale_and_conflated_claims() {
    local text
    for text in \
        "v$PRIOR_PUBLISHED_VERSION ships while validators remain on\n  v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION." \
        "> Live validators still\n> run v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION." \
        "The current live validator fleet is v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION." \
        "All six live validators remain on\n  v$PRIOR_UNPUBLISHED_TAG_VERSION." \
        "> As of $PUBLISHED_DATE, all six live validators run\n> deployed-but-unpublished v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "The current live validator fleet is v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "v$HISTORICAL_UNPUBLISHED_V0831_VERSION is deployed on the live validators." \
        "The dated live validator deployment at v$HISTORICAL_UNPUBLISHED_V0831_VERSION remains current." \
        "The checked-in candidate is $PUBLISHED_VERSION (unpublished and undeployed)." \
        "v$PRIOR_PUBLISHED_VERSION remains the latest published modern release." \
        "The latest published modern release is v$PRIOR_PUBLISHED_VERSION." \
        "**Published update:** v$PRIOR_PUBLISHED_VERSION ships under $PRIOR_PUBLISHED_RELEASE_PROFILE." \
        "Published update: v$PRIOR_PUBLISHED_VERSION." \
        "**Published update**: v$PRIOR_PUBLISHED_VERSION." \
        "*Published release:* v$PRIOR_PUBLISHED_VERSION." \
        "Keep install commands pinned to published v$PRIOR_PUBLISHED_VERSION." \
        "Candidate v$PUBLISHED_VERSION is not published, signed, or deployed." \
        "No v$PUBLISHED_VERSION release was published." \
        "Legacy bridge v$CANDIDATE_LEGACY_BRIDGE_VERSION has not been repinned, qualified, or published." \
        "https://raw.githubusercontent.com/FerrumVir/arc-chain/v$PRIOR_PUBLISHED_VERSION/install.sh" \
        "https://github.com/FerrumVir/arc-chain/releases/tag/v$PRIOR_PUBLISHED_VERSION" \
        "bash install.sh --version $PRIOR_PUBLISHED_VERSION" \
        "## v$PRIOR_PUBLISHED_VERSION release status and quickstart" \
        "As observed on 2026-12-01 (timestamp 1796158474.6879742 UTC), live community inventory is 8 registered identities (5 eligible whole workers, 1 ready partial worker covering only range [0,6))." \
        "Live community inventory has two ready partial workers."
    do
        printf '%b\n' "$text" | contains_stale_current_status_claim || {
            printf 'Stale current-status guard failed to catch: %s\n' "$text"
            return 1
        }
    done
    for text in \
        "v$PUBLISHED_VERSION is the latest published modern release under $PUBLISHED_RELEASE_PROFILE, and all six live public test network validators upgraded and independently finalized on exact v$PUBLISHED_VERSION, so live validators no longer run v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION, v$PRIOR_UNPUBLISHED_TAG_VERSION, or v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "GitHub's global Latest remains legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION, which still pins published v$PRIOR_PUBLISHED_VERSION (historical $PRIOR_PUBLISHED_RELEASE_PROFILE profile against an attested validator baseline of v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION at publication)." \
        "Next legacy bridge candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION pins published v$PUBLISHED_VERSION in source and is not yet qualified, published, or global Latest." \
        "Observer installs enforce release >= $PRIOR_PUBLISHED_VERSION and pin-release.py --tag v$PRIOR_PUBLISHED_VERSION --write was used for v$PUBLISHED_LEGACY_BRIDGE_VERSION." \
        "As observed on $PUBLISHED_DATE (05:48-05:49 UTC), live community inventory is 6 registered worker identities (4 eligible whole workers and 2 ready partial workers covering [0,6) and [6,12), with 4 ranges missing)."
    do
        if printf '%b\n' "$text" | contains_stale_current_status_claim; then
            printf 'Stale current-status guard falsely rejected honest prose: %s\n' "$text"
            return 1
        fi
    done

    for text in \
        "v$PRIOR_UNPUBLISHED_TAG_VERSION was\n  published after validator rollout." \
        "https://raw.githubusercontent.com/FerrumVir/arc-chain/v$PRIOR_UNPUBLISHED_TAG_VERSION/install.sh" \
        "https://github.com/FerrumVir/arc-chain/releases/tag/v$PRIOR_UNPUBLISHED_TAG_VERSION" \
        "bash install.sh --version $PRIOR_UNPUBLISHED_TAG_VERSION" \
        "The legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION pins v$PRIOR_UNPUBLISHED_TAG_VERSION." \
        "v$HISTORICAL_UNPUBLISHED_V0831_VERSION was\n  published after validator rollout." \
        "> Published release:\n> v$HISTORICAL_UNPUBLISHED_V0831_VERSION is now live." \
        "**Published update:** v$HISTORICAL_UNPUBLISHED_V0831_VERSION ships under $PUBLISHED_RELEASE_PROFILE." \
        "Published update: v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "**Published update**: v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "*Published release:* v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "https://raw.githubusercontent.com/FerrumVir/arc-chain/v$HISTORICAL_UNPUBLISHED_V0831_VERSION/install.sh" \
        "https://github.com/FerrumVir/arc-chain/releases/tag/v$HISTORICAL_UNPUBLISHED_V0831_VERSION" \
        "bash install.sh --version $HISTORICAL_UNPUBLISHED_V0831_VERSION" \
        "## v$HISTORICAL_UNPUBLISHED_V0831_VERSION release status and quickstart" \
        "The legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION pins v$HISTORICAL_UNPUBLISHED_V0831_VERSION." \
        "The legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION now pins v$PUBLISHED_VERSION." \
        "v$PUBLISHED_LEGACY_BRIDGE_VERSION pins published v$PUBLISHED_VERSION." \
        "https://github.com/FerrumVir/arc-chain/releases/tag/v$CANDIDATE_LEGACY_BRIDGE_VERSION" \
        "## Published v$CANDIDATE_LEGACY_BRIDGE_VERSION" \
        "Published legacy bridge v$CANDIDATE_LEGACY_BRIDGE_VERSION pins v$PUBLISHED_VERSION." \
        "Qualified bridge v$CANDIDATE_LEGACY_BRIDGE_VERSION is ready." \
        "Legacy bridge v$CANDIDATE_LEGACY_BRIDGE_VERSION is now global Latest." \
        "Global Latest moved to v$CANDIDATE_LEGACY_BRIDGE_VERSION." \
        "v$CANDIDATE_LEGACY_BRIDGE_VERSION passed both published canaries." \
        "v$PUBLISHED_VERSION was promoted to global Latest." \
        "$PUBLISHED_RELEASE_PROFILE authorizes legacy v0.7 migration." \
        "Publication proves live fleet adoption." \
        "Publication establishes 100 active operators." \
        "Complete six-range community coverage is live." \
        "100 active operators are online."
    do
        printf '%b\n' "$text" | contains_unpublished_release_conflation || {
            printf 'Unpublished-release conflation guard failed to catch: %s\n' "$text"
            return 1
        }
    done
    for text in \
        "v$PUBLISHED_VERSION is published (non-global Latest) under $PUBLISHED_RELEASE_PROFILE and refuses legacy v0.7 migration." \
        "Historical immutable tags v$PRIOR_UNPUBLISHED_TAG_VERSION and v$HISTORICAL_UNPUBLISHED_V0831_VERSION remain fixed and not published." \
        "GitHub's global Latest remains legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION (still pinning published v$PRIOR_PUBLISHED_VERSION), while next legacy bridge candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION pins published v$PUBLISHED_VERSION in source and is not yet qualified, published, or global Latest." \
        "Both historical (v0.7.14) and direct (v$PUBLISHED_LEGACY_BRIDGE_VERSION) native qualification and both non-Latest published-asset canaries are required before promoting v$CANDIDATE_LEGACY_BRIDGE_VERSION to Latest." \
        "Publication does not establish installed-node uptake, complete six-range community coverage, or 100 active operators." \
        "## v$PUBLISHED_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)\n> **Candidate note:** This entry records the v$PUBLISHED_VERSION release-preparation snapshot. It does not claim publication, deployment, six-range community coverage, or 100 active operators.\nBoth immutable tags v$PRIOR_UNPUBLISHED_TAG_VERSION and v$HISTORICAL_UNPUBLISHED_V0831_VERSION remain fixed and not published while v$HISTORICAL_UNPUBLISHED_V0831_VERSION is deployed on the live validators; v$PRIOR_PUBLISHED_VERSION remains the latest published modern release, the global Latest v$PUBLISHED_LEGACY_BRIDGE_VERSION legacy bridge still pins v$PRIOR_PUBLISHED_VERSION (legacy bridge v$CANDIDATE_LEGACY_BRIDGE_VERSION has not been repinned, qualified, or published), and candidate v$PUBLISHED_VERSION is not published, signed, or deployed."
    do
        if printf '%b\n' "$text" | contains_unpublished_release_conflation; then
            printf 'Unpublished-release conflation guard falsely rejected honest prose: %s\n' "$text"
            return 1
        fi
    done

    (
        local tmp_changelog extracted
        tmp_changelog="$(mktemp)" || exit 1
        trap 'rm -f -- "$tmp_changelog"' EXIT
        cat <<EOF > "$tmp_changelog"
## v$PUBLISHED_VERSION - Published modern release and v$CANDIDATE_LEGACY_BRIDGE_VERSION legacy-bridge candidate ($PUBLISHED_DATE)

Published v$PUBLISHED_VERSION is live on all six validators; global Latest remains v$PUBLISHED_LEGACY_BRIDGE_VERSION pinning v$PRIOR_PUBLISHED_VERSION, and candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION pins v$PUBLISHED_VERSION in source and is not yet qualified, published, or global Latest.

## v$PUBLISHED_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)

Candidate v$PUBLISHED_VERSION is not published, signed, or deployed; v$PRIOR_PUBLISHED_VERSION remains the latest published modern release.
EOF
        extracted="$(extract_changelog_current_section "$tmp_changelog")"
        if printf '%s\n' "$extracted" | contains_stale_current_status_claim; then
            printf 'Changelog current-section extractor falsely scanned the preserved historical %s snapshot\n' \
                "$HISTORICAL_PREPARATION_SNAPSHOT_DATE"
            exit 1
        fi
        cat <<EOF > "$tmp_changelog"
## v$PUBLISHED_VERSION - Published modern release and v$CANDIDATE_LEGACY_BRIDGE_VERSION legacy-bridge candidate ($PUBLISHED_DATE)

Candidate v$PUBLISHED_VERSION is not published, signed, or deployed.

## v$PUBLISHED_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)

Historical snapshot.
EOF
        extracted="$(extract_changelog_current_section "$tmp_changelog")"
        if ! printf '%s\n' "$extracted" | contains_stale_current_status_claim; then
            printf 'Changelog current-section extractor failed to catch stale prose in the current top entry\n'
            exit 1
        fi
    ) || return 1
}

release_status_and_deployment_boundaries_are_truthful() {
    local file literal changelog_current
    changelog_current="$(extract_changelog_current_section "$CHANGELOG")"
    for file in \
        "$README" \
        "$HEADLESS" \
        "$WALKTHROUGH" \
        "$SCRIPTS_README" \
        "$GETTING_STARTED" \
        "$REPO_ROOT/AGENTS.md"
    do
        for literal in \
            "$PUBLISHED_DATE" \
            "$PUBLISHED_TIMESTAMP" \
            "$PUBLISHED_RELEASE_ID" \
            '30 immutable non-global `Latest` assets' \
            "$PUBLISHED_RELEASE_PROFILE" \
            "$PUBLISHED_COMMIT" \
            "$PUBLISHED_BINARY_SHA256" \
            "$PUBLISHED_PREFLIGHT_RUN" \
            "$PUBLISHED_HANDOFF_RUN" \
            "$PUBLISHED_HANDOFF_ARTIFACT" \
            "$PUBLISHED_HANDOFF_DIGEST" \
            "$PUBLISHED_RELEASE_RUN" \
            "$PUBLISHED_EXPECTED_TAG_PUSH_FAIL_RUN" \
            "$PUBLISHED_MANIFEST_SHA256" \
            "$PUBLISHED_MANIFEST_SIG_SHA256" \
            "$PUBLISHED_ATTESTATION_SHA256" \
            "$PUBLISHED_INSTALLER_SHA256" \
            'six live public test network validators' \
            "upgraded and independently finalized on exact v$PUBLISHED_VERSION" \
            "live validators no longer run v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION, v$PRIOR_UNPUBLISHED_TAG_VERSION, or v$HISTORICAL_UNPUBLISHED_V0831_VERSION" \
            "$PRIOR_UNPUBLISHED_TAG_COMMIT" \
            "$PRIOR_BLOCKED_PUBLICATION_RUN" \
            "$PRIOR_BLOCKED_PUBLICATION_ADVISORY" \
            'cross-spawn' \
            '7.0.6' \
            "$HISTORICAL_UNPUBLISHED_V0831_COMMIT" \
            "$HISTORICAL_UNPUBLISHED_V0831_BINARY_SHA256" \
            "$HISTORICAL_BLOCKED_PUBLICATION_RUN" \
            "$HISTORICAL_BLOCKED_PUBLICATION_JOB" \
            "$HISTORICAL_BLOCKED_PUBLICATION_HIGH_ADVISORY" \
            "$HISTORICAL_BLOCKED_PUBLICATION_MODERATE_ADVISORY" \
            "$HISTORICAL_EXPECTED_TAG_PUSH_FAIL_RUN" \
            'minimatch' \
            '11.0.1' \
            'sdks/typescript' \
            'remain fixed and not published' \
            "legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION (release ID \`$PUBLISHED_LEGACY_BRIDGE_RELEASE_ID\`, 7 assets" \
            "$PRIOR_PUBLISHED_COMMIT" \
            "$PRIOR_PUBLISHED_RELEASE_PROFILE" \
            "attested validator baseline of v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION at publication" \
            "v$CANDIDATE_LEGACY_BRIDGE_VERSION" \
            'not yet qualified, published, or global' \
            'published-canary-linux' \
            'published-canary-v0715-linux' \
            "before promoting v$CANDIDATE_LEGACY_BRIDGE_VERSION to" \
            '05:48–05:49 UTC across all six validator registries' \
            '6 registered worker identities (4 eligible whole workers and 2 ready partial workers covering `[0,6)` and `[6,12)`, with 4 ranges missing: `[12,17)`, `[17,22)`, `[22,27)`, `[27,32)`)' \
            'independent physical operator count is unknown' \
            'validators, fixtures, simulations, CI runners, temporary VMs/downloads, native cohort records, and historical 12-temporary-worker benchmarks are not operators'
        do
            require_normalized_literal "$file" "$literal" \
                "Active documentation must preserve exact v0.8.32 publication, deployment, legacy-bridge, historical, and worker truth ($file)" \
                || return 1
        done
    done
    for literal in \
        "$PUBLISHED_DATE" \
        "$PUBLISHED_TIMESTAMP" \
        "$PUBLISHED_RELEASE_ID" \
        '30 immutable non-global `Latest` assets' \
        "$PUBLISHED_RELEASE_PROFILE" \
        "$PUBLISHED_COMMIT" \
        "$PUBLISHED_BINARY_SHA256" \
        "$PUBLISHED_PREFLIGHT_RUN" \
        "$PUBLISHED_HANDOFF_RUN" \
        "$PUBLISHED_HANDOFF_ARTIFACT" \
        "$PUBLISHED_HANDOFF_DIGEST" \
        "$PUBLISHED_RELEASE_RUN" \
        "$PUBLISHED_EXPECTED_TAG_PUSH_FAIL_RUN" \
        "$PUBLISHED_MANIFEST_SHA256" \
        "$PUBLISHED_MANIFEST_SIG_SHA256" \
        "$PUBLISHED_ATTESTATION_SHA256" \
        "$PUBLISHED_INSTALLER_SHA256" \
        'six live public test network validators' \
        "upgraded and independently finalized on exact v$PUBLISHED_VERSION" \
        "live validators no longer run v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION, v$PRIOR_UNPUBLISHED_TAG_VERSION, or v$HISTORICAL_UNPUBLISHED_V0831_VERSION" \
        "$PRIOR_UNPUBLISHED_TAG_COMMIT" \
        "$PRIOR_BLOCKED_PUBLICATION_RUN" \
        "$PRIOR_BLOCKED_PUBLICATION_ADVISORY" \
        "$HISTORICAL_UNPUBLISHED_V0831_COMMIT" \
        "$HISTORICAL_UNPUBLISHED_V0831_BINARY_SHA256" \
        "$HISTORICAL_BLOCKED_PUBLICATION_RUN" \
        "$HISTORICAL_BLOCKED_PUBLICATION_JOB" \
        "$HISTORICAL_BLOCKED_PUBLICATION_HIGH_ADVISORY" \
        "$HISTORICAL_BLOCKED_PUBLICATION_MODERATE_ADVISORY" \
        "$HISTORICAL_EXPECTED_TAG_PUSH_FAIL_RUN" \
        'remain fixed and not published' \
        "legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION (release ID \`$PUBLISHED_LEGACY_BRIDGE_RELEASE_ID\`, 7 assets" \
        "$PRIOR_PUBLISHED_COMMIT" \
        "$PRIOR_PUBLISHED_RELEASE_PROFILE" \
        "attested validator baseline of v$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION at publication" \
        "Candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION is not yet qualified, published, or global" \
        'previous-bridge-v0715' \
        'published-canary-linux' \
        'published-canary-v0715-linux' \
        '05:48–05:49 UTC across all six validator registries' \
        '6 registered worker identities (4 eligible whole workers and 2 ready partial workers covering `[0,6)` and `[6,12)`, with 4 ranges missing: `[12,17)`, `[17,22)`, `[22,27)`, `[27,32)`)' \
        'independent physical operator count is unknown' \
        'validators, fixtures, simulations, CI runners, temporary VMs/downloads, native cohort records, and historical 12-temporary-worker benchmarks are not operators'
    do
        require_normalized_text_literal "$changelog_current" "$literal" \
            'Current top changelog entry must preserve exact v0.8.32 publication, deployment, legacy-bridge, historical, and worker truth' \
            || return 1
    done

    for file in \
        "$README" \
        "$HEADLESS" \
        "$WALKTHROUGH" \
        "$SCRIPTS_README" \
        "$GETTING_STARTED" \
        "$REPO_ROOT/AGENTS.md" \
        "$LEGACY_BRIDGE_GUIDE"
    do
        if contains_stale_current_status_claim < "$file"; then
            printf 'Active documentation retains stale release, validator, bridge, or inventory status: %s\n' "$file"
            return 1
        fi
        if contains_unpublished_release_conflation < "$file"; then
            printf 'Active documentation conflates unpublished v%s, v%s, or v%s, or misstates publication/coverage/operator boundaries: %s\n' \
                "$PRIOR_UNPUBLISHED_TAG_VERSION" "$HISTORICAL_UNPUBLISHED_V0831_VERSION" "$CANDIDATE_LEGACY_BRIDGE_VERSION" "$file"
            return 1
        fi
    done
    if printf '%s\n' "$changelog_current" | contains_stale_current_status_claim; then
        printf 'Current top changelog entry retains stale release, validator, bridge, or inventory status\n'
        return 1
    fi
    if contains_unpublished_release_conflation < "$CHANGELOG"; then
        printf 'Changelog conflates unpublished v%s, v%s, or v%s, or misstates publication/coverage/operator boundaries\n' \
            "$PRIOR_UNPUBLISHED_TAG_VERSION" "$HISTORICAL_UNPUBLISHED_V0831_VERSION" "$CANDIDATE_LEGACY_BRIDGE_VERSION"
        return 1
    fi
}

candidate_version_is_consistent() {
    local workspace_version desktop_cargo_version desktop_tauri_version
    local desktop_npm_version desktop_npm_lock_version desktop_npm_lock_root_version
    local legacy_bridge_cargo_version
    local current_changelog_line historical_32_line historical_31_line historical_30_line historical_080_line
    workspace_version="$(awk '
        /^\[workspace\.package\]$/ { in_package=1; next }
        /^\[/ { in_package=0 }
        in_package && /^version[[:space:]]*=/ {
            gsub(/[[:space:]\"]/, "", $0)
            sub(/^version=/, "", $0)
            print
            exit
        }
    ' "$REPO_ROOT/Cargo.toml")"
    desktop_cargo_version="$(awk '
        /^\[package\]$/ { in_package=1; next }
        /^\[/ { in_package=0 }
        in_package && /^version[[:space:]]*=/ {
            gsub(/[[:space:]\"]/, "", $0)
            sub(/^version=/, "", $0)
            print
            exit
        }
    ' "$REPO_ROOT/desktop/src-tauri/Cargo.toml")"
    legacy_bridge_cargo_version="$(awk '
        /^\[package\]$/ { in_package=1; next }
        /^\[/ { in_package=0 }
        in_package && /^version[[:space:]]*=/ {
            gsub(/[[:space:]\"]/, "", $0)
            sub(/^version=/, "", $0)
            print
            exit
        }
    ' "$REPO_ROOT/crates/arc-legacy-bridge/Cargo.toml")"
    desktop_tauri_version="$(python3 -c \
        'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["version"])' \
        "$REPO_ROOT/desktop/src-tauri/tauri.conf.json")"
    desktop_npm_version="$(python3 -c \
        'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["version"])' \
        "$REPO_ROOT/desktop/package.json")"
    desktop_npm_lock_version="$(python3 -c \
        'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["version"])' \
        "$REPO_ROOT/desktop/package-lock.json")"
    desktop_npm_lock_root_version="$(python3 -c \
        'import json,sys; print(json.load(open(sys.argv[1], encoding="utf-8"))["packages"][""]["version"])' \
        "$REPO_ROOT/desktop/package-lock.json")"

    assert_equals "$PUBLISHED_VERSION" "$workspace_version" \
        'workspace version does not match the published modern release' || return 1
    assert_equals "$PUBLISHED_VERSION" "$desktop_cargo_version" \
        'desktop Cargo version does not match the published modern release' || return 1
    assert_equals "$CANDIDATE_LEGACY_BRIDGE_VERSION" "$legacy_bridge_cargo_version" \
        'legacy bridge crate version must match the unpublished v0.7.16 candidate' || return 1
    assert_equals "$PUBLISHED_VERSION" "$desktop_tauri_version" \
        'Tauri version does not match the published modern release' || return 1
    assert_equals "$PUBLISHED_VERSION" "$desktop_npm_version" \
        'desktop npm package version does not match the published modern release' || return 1
    assert_equals "$PUBLISHED_VERSION" "$desktop_npm_lock_version" \
        'desktop npm lock document version does not match the published modern release' || return 1
    assert_equals "$PUBLISHED_VERSION" "$desktop_npm_lock_root_version" \
        'desktop npm lock package root does not match the published modern release' || return 1
    require_literal "$RELEASE_WORKFLOW" '"desktop-npm-lock-root:$DESKTOP_NPM_LOCK_ROOT_VERSION"' \
        'release tag gate does not validate the npm lock package root' || return 1
    require_literal "$CHANGELOG" "## v$PUBLISHED_VERSION - Published modern release and v$CANDIDATE_LEGACY_BRIDGE_VERSION legacy-bridge candidate ($PUBLISHED_DATE)" \
        'changelog is missing the current post-publication and legacy-bridge candidate entry' || return 1
    require_literal "$CHANGELOG" "## v$PUBLISHED_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)" \
        'changelog must preserve the dated 2026-12-01 v0.8.32 release-preparation snapshot unchanged' || return 1
    require_literal "$CHANGELOG" "## v$HISTORICAL_UNPUBLISHED_V0831_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)" \
        'changelog must preserve the historical v0.8.31 release-preparation snapshot' || return 1
    require_literal "$CHANGELOG" "## v$PRIOR_UNPUBLISHED_TAG_VERSION - Release-preparation snapshot (2026-11-30)" \
        'changelog must preserve the historical v0.8.30 release-preparation snapshot' || return 1
    require_literal "$CHANGELOG" '## v0.8.0 - Release-preparation snapshot (2026-08-31)' \
        'changelog no longer preserves the historical v0.8.0 source-freeze heading' || return 1
    require_literal "$CHANGELOG" 'Tag-stable lifecycle note' \
        'changelog lifecycle statement can become false after publication' || return 1
    current_changelog_line="$(first_literal_line "$CHANGELOG" "## v$PUBLISHED_VERSION - Published modern release and v$CANDIDATE_LEGACY_BRIDGE_VERSION legacy-bridge candidate ($PUBLISHED_DATE)")"
    historical_32_line="$(first_literal_line "$CHANGELOG" "## v$PUBLISHED_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)")"
    historical_31_line="$(first_literal_line "$CHANGELOG" "## v$HISTORICAL_UNPUBLISHED_V0831_VERSION - Release-preparation snapshot ($HISTORICAL_PREPARATION_SNAPSHOT_DATE)")"
    historical_30_line="$(first_literal_line "$CHANGELOG" "## v$PRIOR_UNPUBLISHED_TAG_VERSION - Release-preparation snapshot (2026-11-30)")"
    historical_080_line="$(first_literal_line "$CHANGELOG" '## v0.8.0 - Release-preparation snapshot (2026-08-31)')"
    if [ -z "$current_changelog_line" ] || [ -z "$historical_32_line" ] \
        || [ -z "$historical_31_line" ] || [ -z "$historical_30_line" ] \
        || [ -z "$historical_080_line" ] \
        || [ "$current_changelog_line" -ge "$historical_32_line" ] \
        || [ "$historical_32_line" -ge "$historical_31_line" ] \
        || [ "$historical_31_line" -ge "$historical_30_line" ] \
        || [ "$historical_30_line" -ge "$historical_080_line" ]; then
        printf 'changelog entries must remain newest-first with preserved dated historical snapshots below the current entry\n'
        return 1
    fi
    require_normalized_literal "$CHANGELOG" \
        "Modern v$PUBLISHED_VERSION is published (non-global \`Latest\`) and live on all six production validators. GitHub's global \`Latest\` remains legacy bridge v$PUBLISHED_LEGACY_BRIDGE_VERSION (pinning v$PRIOR_PUBLISHED_VERSION). Legacy bridge candidate v$CANDIDATE_LEGACY_BRIDGE_VERSION (pinning published v$PUBLISHED_VERSION) is checked in and is not yet qualified, published, or promoted to \`Latest\`. This entry does not claim installed-node uptake, complete six-range community coverage, or 100 active operators." \
        'changelog current publication note must keep global Latest, candidate bridge, uptake, coverage, and operator boundaries' || return 1
    require_normalized_literal "$CHANGELOG" \
        "This entry records the v$PUBLISHED_VERSION release-preparation snapshot. It does not claim publication, deployment, six-range community coverage, or 100 active operators." \
        'changelog must preserve the dated 2026-12-01 v0.8.32 release-preparation note intact' || return 1
    [ "$PUBLISHED_VERSION" != "$PRIOR_PUBLISHED_VERSION" ] || {
        printf 'published modern release version must advance beyond prior published v0.8.29\n'
        return 1
    }
    [ "$PUBLISHED_VERSION" != "$HISTORICAL_ATTESTED_VALIDATOR_BASELINE_VERSION" ] || {
        printf 'published modern release version must remain distinct from historical v0.8.26 baseline\n'
        return 1
    }
    [ "$PUBLISHED_VERSION" != "$PRIOR_UNPUBLISHED_TAG_VERSION" ] || {
        printf 'published modern release version must remain distinct from fixed unpublished v0.8.30\n'
        return 1
    }
    [ "$PUBLISHED_VERSION" != "$HISTORICAL_UNPUBLISHED_V0831_VERSION" ] || {
        printf 'published modern release version must remain distinct from fixed unpublished v0.8.31\n'
        return 1
    }
    [ "$CANDIDATE_LEGACY_BRIDGE_VERSION" != "$PUBLISHED_LEGACY_BRIDGE_VERSION" ] || {
        printf 'candidate legacy bridge version must advance beyond published global Latest bridge\n'
        return 1
    }
    assert_equals 'existing-recovered-chain-update-v1' "$PUBLISHED_RELEASE_PROFILE" \
        'published v0.8.32 release profile must be existing-recovered-chain-update-v1' || return 1
    [ "$PUBLISHED_RELEASE_PROFILE" != "$PRIOR_PUBLISHED_RELEASE_PROFILE" ] || {
        printf 'v0.8.32 release profile must remain distinct from historical v0.8.29 desktop-update-existing-validators-v1 profile\n'
        return 1
    }
    require_literal "$README" "## v$PUBLISHED_VERSION release status and quickstart" \
        'README does not identify the current published release' || return 1
    require_literal "$README" "[v$PUBLISHED_VERSION release status and quickstart](#v${PUBLISHED_VERSION//./}-release-status-and-quickstart)" \
        'README current-status link must target the published release heading' || return 1
    require_normalized_literal "$README" \
        "**Published update:** v$PUBLISHED_VERSION is the latest published modern release" \
        'README current-status summary must identify published v0.8.32' || return 1
    require_literal "$README" 'Partial-worker readiness and submitted shard steps are not whole jobs' \
        'README must distinguish partial-worker readiness and steps from whole jobs' || return 1
    require_literal "$README" 'Multi-worker partial-shard rewards remain disabled' \
        'README must state that partial-shard rewards remain disabled' || return 1
    require_literal "$REPO_ROOT/AGENTS.md" '### Whole-model compatibility path' \
        'agent guide must scope whole-model routing separately from partial sharding' || return 1
    require_literal "$REPO_ROOT/AGENTS.md" 'The integrated desktop path described above selects this runtime for eligible' \
        'agent guide must acknowledge the integrated desktop partial-worker path' || return 1
    require_normalized_literal "$REPO_ROOT/AGENTS.md" \
        "The latest published modern release is v$PUBLISHED_VERSION" \
        'agent guide must identify published modern release v0.8.32' || return 1
    require_normalized_literal "$REPO_ROOT/AGENTS.md" \
        "The doc contract test pins the published modern release at $PUBLISHED_VERSION" \
        'agent guide doc-contract summary must reflect published v0.8.32 and unpublished candidate v0.7.16' || return 1
    require_literal "$README" 'Source-freeze snapshot (2026-08-31; tag-stable)' \
        'README release status is not preserved as a dated source-freeze fact' || return 1
    require_literal "$README" 'pre-tag statement, not a live status probe' \
        'README can be mistaken for a live publication-status probe' || return 1
}

candidate_install_commands_are_exact_and_honest() {
    local exact_url="https://raw.githubusercontent.com/FerrumVir/arc-chain/v$PUBLISHED_VERSION/install.sh"
    local digest_line download_line execute_line file
    local installer_sha="$PUBLISHED_INSTALLER_SHA256"
    for file in "$README" "$HEADLESS" "$WALKTHROUGH" "$SCRIPTS_README"; do
        require_literal "$file" "$exact_url" \
            'install guide does not download the exact published v0.8.32 installer tag' || return 1
        require_literal "$file" "--version $PUBLISHED_VERSION" \
            'install guide does not pin the matching v0.8.32 installer version' || return 1
        require_literal "$file" "$installer_sha" \
            'install guide does not pin the exact installer SHA-256' || return 1
        require_literal "$file" "ARC_INSTALL_SHA256=$installer_sha" \
            'install guide does not bind the downloaded script to its digest' || return 1
        require_literal "$file" 'sha256sum -c -' \
            'install guide does not verify the bootstrap on Linux' || return 1
        require_literal "$file" 'shasum -a 256 -c -' \
            'install guide does not verify the bootstrap on macOS' || return 1
        require_literal "$file" "--proto '=https' --proto-redir '=https' --tlsv1.2" \
            'install guide permits a non-HTTPS bootstrap or redirect' || return 1
        require_literal "$file" "The v$PUBLISHED_VERSION update profile refuses legacy v0.7 migration. A separately qualified cutover release with authentic cutover and retirement evidence is required." \
            'install guide must state that the v0.8.32 update profile refuses legacy v0.7 migration' || return 1
        require_literal "$file" "$PUBLISHED_RELEASE_PROFILE" \
            'install guide omits the exact existing-recovered-chain-update-v1 profile' || return 1
        require_normalized_literal "$file" \
            "upgraded and independently finalized on exact v$PUBLISHED_VERSION" \
            'install guide omits the live v0.8.32 validator finalization evidence' || return 1
        require_normalized_literal "$file" \
            'not yet qualified, published, or global' \
            'install guide must distinguish unpublished candidate v0.7.16 from published global Latest v0.7.15' || return 1
        download_line="$(grep -nF -- "$exact_url" "$file" | head -n 1 | cut -d: -f1)"
        digest_line="$(grep -nF -- "ARC_INSTALL_SHA256=$installer_sha" "$file" | head -n 1 | cut -d: -f1)"
        execute_line="$(grep -nF -- "bash install.sh --version $PUBLISHED_VERSION" "$file" | head -n 1 | cut -d: -f1)"
        if [ -z "$download_line" ] || [ -z "$digest_line" ] || [ -z "$execute_line" ] \
            || [ "$download_line" -ge "$digest_line" ] || [ "$digest_line" -ge "$execute_line" ]; then
            printf 'install guide executes install.sh before verifying the pinned digest: %s\n' "$file"
            return 1
        fi
    done
    require_literal "$HEADLESS" 'SHA256SUMS.sig' \
        'headless guide omits the detached release-manifest signature' || return 1
    require_literal "$HEADLESS" 'arc-release-manifest-v1' \
        'headless guide omits the exact signature namespace' || return 1
    if grep -Fq '0.7.12' "$README" "$HEADLESS" "$WALKTHROUGH" "$ROLLOUT"; then
        printf 'the superseded v0.7.12 candidate remains in active v0.8.0 operator docs\n'
        return 1
    fi
}

headless_worker_mode_and_desktop_profile_are_truthful() {
    local file literal
    if grep -Fq 'Headless `--model` installs remain whole-model workers.' "$README"; then
        printf 'Document auto mode: eligible model-backed installs now select partial shards.\n'
        return 1
    fi
    for file in "$README" "$HEADLESS"; do
        for literal in \
            "bash install.sh --version $PUBLISHED_VERSION --no-service --no-auto-update" \
            "bash install.sh --version $PUBLISHED_VERSION --model /absolute/path/to/model.gguf" \
            "bash install.sh --version $PUBLISHED_VERSION --worker-mode full --model /absolute/path/to/model.gguf" \
            "bash install.sh --version $PUBLISHED_VERSION --worker-mode shard --model /absolute/path/to/model.gguf" \
            'defaults to `auto`' \
            'worker-policy.conf' \
            'community-shard-worker --check-only' \
            'nominal 16 GB RAM floor'
        do
            require_literal "$file" "$literal" \
                'Document the supported worker modes, qualification checks, and manual update path.' || return 1
        done
        grep -Fiq 'same-version' "$file" || {
            printf 'Document same-version worker-policy reconciliation: %s\n' "$file"
            return 1
        }
    done
    require_literal "$WALKTHROUGH" \
        "bash install.sh --version $PUBLISHED_VERSION --worker-mode full --model /absolute/path/to/model.gguf" \
        'Use explicit --worker-mode full in the whole-job reward walkthrough.' || return 1
    if grep -En 'bash install\.sh .*--model' "$WALKTHROUGH" | grep -Fvq -- '--worker-mode full'; then
        printf 'Add --worker-mode full to every model install in the whole-job reward walkthrough.\n'
        return 1
    fi
}

production_origins_and_evidence_are_exact() {
    local origin
    for origin in \
        https://149.28.32.76 \
        https://140.82.16.112 \
        https://136.244.109.1 \
        https://104.238.171.11 \
        https://202.182.107.41 \
        https://149.28.153.31
    do
        require_literal "$README" "$origin" \
            'README is missing an exact production HTTPS origin' || return 1
        require_literal "$REPO_ROOT/desktop/src-tauri/src/rpc_client.rs" "$origin" \
            'Rust desktop defaults are missing an exact production HTTPS origin' || return 1
        require_literal "$REPO_ROOT/desktop/src/lib/tauri.ts" "$origin" \
            'browser fallback defaults are missing an exact production HTTPS origin' || return 1
    done

    if grep -Eq 'releases/latest/download/arc-(node|cli|desktop)' "$README"; then
        printf 'README still sends a release asset through the stale moving latest alias\n'
        return 1
    fi
    require_literal "$README" 'only a successful mined receipt confirms the 1 ARC credit' \
        'README presents faucet submission as confirmed credit' || return 1
    require_literal "$README" 'confirmed mined `0x25` receipt rows' \
        'README does not define the worker earnings evidence boundary' || return 1
    require_literal "$README" 'otherwise the value is null and the API returns the reason' \
        'README does not define fail-closed projected earnings' || return 1
    require_literal "$WALKTHROUGH" '/community/reward_receipt/$ARC_REWARD_TX' \
        'walkthrough does not poll the exact reward receipt endpoint' || return 1
    require_literal "$WALKTHROUGH" 'mined_failed|receipt_unavailable)' \
        'walkthrough does not stop on the exact terminal reward failure states' || return 1
    require_literal "$WALKTHROUGH" '.submitted==true and .included==true' \
        'walkthrough does not require submitted and included receipt evidence' || return 1
    require_literal "$WALKTHROUGH" '.receipt_url==( "/community/reward_receipt/" + .tx_hash )' \
        'walkthrough does not bind receipt_url to the exact transaction' || return 1

    require_literal "$README" 'SHA-pinned Caddy 2.11.4' \
        'README omits the exact candidate direct-IP TLS gateway' || return 1
    require_literal "$ROLLOUT" "Let's Encrypt's production ACME" \
        'rollout omits the public direct-IP certificate issuer' || return 1
    require_literal "$ROLLOUT" '`shortlived` profile and HTTP-01 challenge' \
        'rollout omits the direct-IP certificate profile/challenge boundary' || return 1
    require_literal "$REPO_ROOT/scripts/recovery/recovery_rollout.py" \
        'profile shortlived' \
        'rollout implementation no longer pins the short-lived ACME profile' || return 1
    require_literal "$REPO_ROOT/scripts/recovery/recovery_rollout.py" \
        'disable_tlsalpn_challenge' \
        'rollout implementation no longer forces the HTTP-01 path' || return 1
    if grep -ERq 'https://[0-9-]+[.](nip|sslip)[.]io' \
        "$README" "$CHANGELOG" "$HEADLESS" "$WALKTHROUGH" "$ROLLOUT" \
        "$GETTING_STARTED" "$REPO_ROOT/scripts/recovery/README.md"; then
        printf 'active candidate documentation retains a wildcard-DNS RPC origin\n'
        return 1
    fi
}

manual_updater_commands_are_identical() {
    local user_command system_command file
    user_command='"$HOME/.arc/bin/arc-installer" --update-only --install-dir "$HOME/.arc"'
    system_command='sudo /var/lib/arc-chain/bin/arc-installer --update-only --install-dir /var/lib/arc-chain --system-service'
    for file in "$README" "$HEADLESS"; do
        require_literal "$file" "$user_command" \
            'user updater command drifted between operator docs' || return 1
        require_literal "$file" "$system_command" \
            'system updater command drifted between operator docs' || return 1
    done
    require_literal "$HEADLESS" "do not pin v$PUBLISHED_VERSION" \
        'updater docs do not distinguish discovery from the pinned initial install' || return 1
}

headless_platform_claims_match_release_assets() {
    local asset
    for asset in \
        arc-node-linux-x86_64 \
        arc-node-linux-arm64 \
        arc-node-macos-arm64 \
        arc-node-macos-x86_64 \
        arc-node-windows-x86_64.exe
    do
        require_literal "$HEADLESS" "$asset" \
            'headless target table is missing a required release asset' || return 1
    done
    require_literal "$HEADLESS" 'There is no' \
        'headless guide does not call out unsupported combinations' || return 1
    require_literal "$HEADLESS" 'no Windows ARM64 release' \
        'headless guide incorrectly leaves Windows ARM64 support ambiguous' || return 1
    for release_claim in \
        'built on the oldest supported Ubuntu baseline, 22.04' \
        '22.04, 24.04, and 26.04 containers with `DISPLAY` unset' \
        'Linux ARM64 is built on Ubuntu 24.04 ARM'
    do
        require_literal "$HEADLESS" "$release_claim" \
            'headless guide omits the enforced Ubuntu compatibility boundary' || return 1
    done
    for readme_claim in \
        'built on Ubuntu 22.04 and must boot with `DISPLAY` unset on Ubuntu 22.04' \
        'the ARM64 artifact has the same GUI-free'
    do
        require_literal "$README" "$readme_claim" \
            'README omits the enforced Ubuntu compatibility boundary' || return 1
    done
}

desktop_and_release_notes_match_the_artifact_and_reward_contract() {
    local asset release_notes flat_notes
    release_notes="$(awk '
        /^[[:space:]]+RELEASE_NOTES:[[:space:]]+[|]$/ { capture=1; next }
        capture && /^[[:space:]]+run:[[:space:]]+[|]$/ { exit }
        capture { print }
    ' "$RELEASE_WORKFLOW")"

    for asset in \
        arc-node-linux-x86_64 \
        arc-cli-linux-x86_64 \
        arc-node-linux-arm64 \
        arc-cli-linux-arm64 \
        arc-node-macos-arm64 \
        arc-cli-macos-arm64 \
        arc-node-macos-x86_64 \
        arc-cli-macos-x86_64 \
        arc-node-windows-x86_64.exe \
        arc-cli-windows-x86_64.exe \
        arc-desktop-macos-arm64.dmg \
        arc-desktop-macos-x86_64.dmg \
        arc-desktop-windows-x86_64-setup.exe \
        arc-desktop-windows-x86_64.msi \
        arc-desktop-linux-x86_64.AppImage \
        arc-desktop-linux-x86_64.deb \
        arc-desktop-linux-x86_64.rpm
    do
        printf '%s\n' "$release_notes" | grep -Fq -- "$asset" || {
            printf 'generated v0.8.0 release notes omit exact artifact name: %s\n' "$asset"
            return 1
        }
    done

    for asset in \
        arc-desktop-macos-arm64.dmg \
        arc-desktop-macos-x86_64.dmg \
        arc-desktop-windows-x86_64-setup.exe \
        arc-desktop-windows-x86_64.msi \
        arc-desktop-linux-x86_64.AppImage \
        arc-desktop-linux-x86_64.deb \
        arc-desktop-linux-x86_64.rpm
    do
        require_literal "$README" "$asset" \
            'README desktop table drifted from a normalized release asset' || return 1
    done

    for literal in \
        'Linux ARM64 is headless-only' \
        'unattended installs are on by default' \
        'Install signed app updates' \
        'Check for app' \
        'stake-zero' \
        'only a successful mined `0x25`' \
        'Projected earnings are' \
        'null with an explicit reason'
    do
        printf '%s\n' "$release_notes" | grep -Fq -- "$literal" || {
            printf 'generated v0.8.0 release notes omit required support/evidence copy: %s\n' "$literal"
            return 1
        }
    done

    flat_notes="$(printf '%s\n' "$release_notes" | sed -E 's/^[[:space:]]+//' | tr '\n' ' ')"
    if printf '%s\n' "$flat_notes" | grep -Fq -- 'without confirmation'; then
        printf 'generated release notes still claim updates wait for confirmation\n'
        return 1
    fi
    grep -Eq '^[[:space:]]+auto_install_updates: true,' "$REPO_ROOT/desktop/src-tauri/src/types.rs" || {
        printf 'release notes say unattended installs are on by default, but NodeConfig::default disagrees\n'
        return 1
    }
    for literal in \
        'Install signed app updates automatically when idle' \
        'Check for app updates automatically'
    do
        printf '%s\n' "$flat_notes" | grep -Fq -- "\"$literal\"" || {
            printf 'release notes do not quote the Settings switch exactly: %s\n' "$literal"
            return 1
        }
        require_literal "$REPO_ROOT/desktop/src/screens/Settings.tsx" "$literal" \
            'release notes name a Settings switch the app does not show' || return 1
    done

    for literal in \
        'ARC_INSTALL_SHA256=__ARC_INSTALL_SHA256__' \
        'installer_row="$(/usr/bin/sha256sum release-files/install.sh)"' \
        'installer_sha256="${installer_row%% *}"' \
        "placeholder_count=\"\$(/usr/bin/grep -Fo '__ARC_INSTALL_SHA256__'" \
        'RELEASE_NOTES="${RELEASE_NOTES/__ARC_INSTALL_SHA256__/$installer_sha256}"' \
        'Installer-digest placeholder survived release-note materialization.'
    do
        require_literal "$RELEASE_WORKFLOW" "$literal" \
            'generated release notes do not materialize the exact bootstrap digest' || return 1
    done

    if grep -Eq 'releases/(download|tag)/v0[.]7[.](10|11)|releases/latest/download/arc-(node|cli|desktop)' \
        "$README" "$HEADLESS" "$WALKTHROUGH"; then
        printf 'an active v0.8.0 guide still links a stale desktop-only or moving binary asset\n'
        return 1
    fi
}

activation_and_archived_guides_fail_closed_in_copy() {
    require_literal "$HEADLESS" 'Absence means consensus' \
        'headless guide does not explain absent activation fail-closed behavior' || return 1
    require_literal "$WALKTHROUGH" 'An absent genesis activation fails closed' \
        'walkthrough does not stop reward claims when activation is absent' || return 1
    require_literal "$ROLLOUT" 'Absence is the fail-closed disabled state' \
        'rollout does not define the disabled activation representation' || return 1

    require_literal "$GETTING_STARTED" 'Source-freeze recovery notice (2026-08-31; tag-stable)' \
        'stale GUI guide lacks a recovery warning' || return 1
    require_literal "$STATUS_DOC" 'do **not** rely on the live, one-command join' \
        'archived status still presents old live/install claims without warning' || return 1
    require_literal "$ANNOUNCEMENT" 'DO NOT PUBLISH OR USE AS CURRENT INSTALL INSTRUCTIONS' \
        'archived announcement can still be mistaken for current marketing copy' || return 1
    require_literal "$DEMO_RUNBOOK" 'Do not use the legacy v0.7.7 installer' \
        'old demo runbook still presents v0.7.7 as the current CLI path' || return 1
    require_literal "$SESSION_HANDOFF" 'Historical implementation handoff, not current rollout state' \
        'old inference session handoff can be mistaken for current rollout state' || return 1
    require_literal "$DESKTOP_CANONICAL" 'Historical recovery note, not the current desktop contract' \
        'old canonical-desktop snapshot lacks an archive boundary' || return 1
    require_literal "$DESKTOP_DISTRIBUTION" 'Historical planning document, not a v0.8.0 ship checklist' \
        'old Android distribution plan can be mistaken for the v0.8 ship gate' || return 1
    require_literal "$DESKTOP_GAPS" 'Historical gap list, not current release status' \
        'old desktop gap list can be mistaken for current release status' || return 1
    require_literal "$CLAUDE_GUIDE" 'Do not use this file as current operator guidance' \
        'old session guide can be mistaken for live-network instructions' || return 1
    if grep -Eq 'ARC[.]Node[_-]0[.]7[.]11|ARC[.]Node-0[.]7[.]11' "$GETTING_STARTED"; then
        printf 'Getting Started still contains stale v0.7.11 Linux package commands\n'
        return 1
    fi
}

readme_counts_and_desktop_secret_copy_match_the_tree() {
    local rust_lines rust_tests
    rust_lines="$(cd "$REPO_ROOT" && git ls-files -z --cached --others \
        --exclude-standard -- '*.rs' ':(exclude)vendor/**' | \
        xargs -0 wc -l | awk 'END { print $1 }')"
    rust_tests="$(cd "$REPO_ROOT" && git ls-files -z --cached --others \
        --exclude-standard -- '*.rs' ':(exclude)vendor/**' | \
        xargs -0 grep -Eh '^[[:space:]]*#\[(tokio::)?test' | wc -l | tr -d ' ')"
    [ "$rust_lines" -ge 220000 ] || {
        printf 'README 220K+ Rust badge exceeds current measured non-vendored source lines: %s\n' "$rust_lines"
        return 1
    }
    [ "$rust_tests" -ge 2100 ] || {
        printf 'README 2,100+ Rust-test badge exceeds current non-vendored defined tests: %s\n' "$rust_tests"
        return 1
    }
    for literal in \
        '![Rust](https://img.shields.io/badge/Rust-220K%2B_LOC-orange)' \
        '![Tests](https://img.shields.io/badge/Rust_tests-2%2C100%2B_defined-brightgreen)' \
        'more than 220,000 physical lines of checked-in,' \
        'More than 2,100 Rust test functions' \
        'non-vendored Rust across ARC' \
        'plus one narrowly' \
        'vendored `wasmer-derive` workspace member'
    do
        require_literal "$README" "$literal" \
            'README source inventory is stale or not reproducible' || return 1
    done
    if grep -Eq '121,900|1,363|34-endpoint|Every line is original|Built solo from scratch, every line' "$README"; then
        printf 'README retains a disproven source-count, endpoint-count, or authorship claim\n'
        return 1
    fi
    require_literal "$DESKTOP_README" 'recovery phrase is present' \
        'desktop README falsely implies the native store excludes its signing secret' || return 1
    require_literal "$GETTING_STARTED" "[v$PUBLISHED_VERSION release](https://github.com/FerrumVir/arc-chain/releases/tag/v$PUBLISHED_VERSION)" \
        'GUI install link must name the verified published release' || return 1
    require_literal "$DESKTOP_FIRST_RUN" 'Compute contribution requires at least 16 GB nominal RAM.' \
        'first-run guide must scope the RAM floor to compute, not the desktop app' || return 1
    require_literal "$DESKTOP_FIRST_RUN" 'connect to the pinned coordinator, acquire a shard lease, and then load' \
        'first-run guide must place authenticated assignment before partial model loading' || return 1
    require_literal "$DESKTOP_FIRST_RUN" 'Partial steps are not completed answers or rewards. Multi-worker rewards remain disabled.' \
        'first-run guide must distinguish partial work from completed answers and reward settlement' || return 1
    require_literal "$GETTING_STARTED" "v$PUBLISHED_VERSION does not yet use an OS keychain" \
        'user guide omits the desktop recovery-secret storage boundary' || return 1
    require_literal "$DESKTOP_FIRST_RUN" 'only a successful mined receipt' \
        'first-run guide still upgrades faucet submission into confirmed credit' || return 1
}

persistence_rpc_and_transaction_copy_match_the_installer() {
    local file
    for file in "$README" "$HEADLESS" "$WALKTHROUGH"; do
        require_literal "$file" 'genesis.network-hash' \
            'active operator copy omits the persisted network-identity marker' || return 1
    done
    require_literal "$README" 'Do not reuse a v0.7.11-or-earlier data directory.' \
        'README does not fail closed on v2 WAL reuse' || return 1
    require_literal "$HEADLESS" "Do not point v$PUBLISHED_VERSION at a v0.7.11-or-earlier data directory." \
        'headless guide does not require a fresh observer data directory' || return 1
    require_literal "$WALKTHROUGH" 'Validators need the approved canonical checkpoint migration instead.' \
        'walkthrough omits the validator checkpoint-only migration rule' || return 1
    require_literal "$WALKTHROUGH" 'ARC_SERVICE_SCOPE=' \
        'walkthrough hard-codes the wrong service manager for adopted v0.7 nodes' || return 1
    require_literal "$WALKTHROUGH" 'system-user) sudo systemctl' \
        'walkthrough omits the migrated Linux global-service scope' || return 1
    for literal in \
        'ARC_USER_CONFIG="$HOME/.arc/install.conf"' \
        'ARC_SYSTEM_ROOT=/var/lib/arc-chain' \
        'ARC_SYSTEM_CONFIG="$ARC_SYSTEM_ROOT/install.conf"' \
        'if [ "$(uname -s)" = Linux ]' \
        'ARC_SYSTEM_STATE="$(sudo /bin/sh -c ' \
        'printf present' \
        'printf absent' \
        'ARC_SYSTEM_STATE=absent' \
        'could not safely inspect ARC system config' \
        'ambiguous user and system ARC installations' \
        'ARC_INSTALL_ROOT="$ARC_SYSTEM_ROOT"' \
        'ARC_INSTALL_ROOT="$HOME/.arc"' \
        'ARC_RPC_PORT="$(arc_read_config '\''s/^rpc_port=//p'\'')"' \
        'ARC_SERVICE_SCOPE="$(arc_read_config '\''s/^service_scope=//p'\'')"' \
        '"$ARC_INSTALL_ROOT/bin/arc-node" --version' \
        'http://127.0.0.1:$ARC_RPC_PORT/health' \
        'http://127.0.0.1:$ARC_RPC_PORT/node/info' \
        'system) sudo systemctl --no-pager status arc-node ;;'
    do
        require_literal "$WALKTHROUGH" "$literal" \
            'walkthrough does not select and inspect the installed root/config fail-closed' || return 1
    done
    if grep -Fq 'http://127.0.0.1:9944' "$WALKTHROUGH"; then
        printf 'walkthrough bypasses the installer-derived RPC port\n'
        return 1
    fi
    require_literal "$README" 'bind RPC to `127.0.0.1` only' \
        'README does not disclose the managed loopback-only RPC default' || return 1
    require_literal "$HEADLESS" 'bound only to `127.0.0.1`' \
        'headless guide does not disclose the loopback-only RPC default' || return 1
    require_literal "$HEADLESS" 'restores that complete snapshot' \
        'headless guide still describes a binary-only rollback' || return 1
    require_literal "$README" 'rollback is not a migration' \
        'README could present install rollback as persisted-state migration' || return 1
    require_literal "$README" 'same-generation single-writer guard' \
        'README could imply the v0.8 lock fences released v0.7 processes' || return 1
    require_literal "$HEADLESS" 'Released v0.7 binaries acquire neither lock' \
        'headless guide omits the cross-generation lock boundary' || return 1
    require_literal "$ROLLOUT" 'released v0.7 validators do not acquire it' \
        'validator runbook could treat the v0.8 lock as legacy quiescence' || return 1
    require_literal "$DESKTOP_FIRST_RUN" 'released v0.7 binaries do not' \
        'desktop first-run guide omits the cross-generation lock boundary' || return 1
}

community_support_and_history_copy_is_actionable() {
    for literal in \
        '### Community support answer sheet' \
        'Publishing v0.8.0 alone does not update them.' \
        'intentionally not promoted to GitHub' \
        'unsigned legacy updater is not allowed' \
        '[2–3 minute community-node walkthrough]' \
        '## Block-level history and explorer continuity' \
        'The recovery boundary is exactly `H+1`' \
        'no public explorer URL is supported yet.'
    do
        require_literal "$README" "$literal" \
            'README omits a current community support or history-continuity answer' || return 1
    done

    for literal in \
        '### Troubleshooting and permissions' \
        'Do not use' \
        '`chmod -R 777`' \
        '`chown -R`' \
        'Do not mix the two scopes.' \
        'scripts/arc-diagnose.sh'
    do
        require_literal "$HEADLESS" "$literal" \
            'headless guide omits a safe permission or diagnostic instruction' || return 1
    done

    for literal in \
        '#### Download and verify the exact worker model' \
        'exactly 4,081,004,224 bytes' \
        '191239b3e26b2882fb56''2ffccdd1cf0f65402adb' \
        '08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa' \
        "--proto '=https' --proto-redir '=https' --tlsv1.2" \
        'sha256sum -c -' \
        'shasum -a 256 -c -'
    do
        require_literal "$HEADLESS" "$literal" \
            'headless guide omits the exact worker-model acquisition contract' || return 1
    done

    require_literal "$WALKTHROUGH" 'download-and-verify-the-exact-worker-model' \
        'recording walkthrough does not point to the exact pre-staged model procedure' || return 1

    if grep -R -Fq -- '/resolve/main/' \
        "$HEADLESS" "$SESSION_HANDOFF" "$REPO_ROOT/docs/TIER1_ONCHAIN_INFERENCE_PLAN.md"; then
        printf '%s\n' 'operator model-acquisition documentation uses a mutable Hugging Face revision'
        return 1
    fi
    for model_doc in \
        "$HEADLESS" \
        "$SESSION_HANDOFF" \
        "$REPO_ROOT/docs/TIER1_ONCHAIN_INFERENCE_PLAN.md" \
        "$REPO_ROOT/papers/foundations-trustworthy-ai.typ"
    do
        require_literal "$model_doc" '191239b3e26b2882fb56''2ffccdd1cf0f65402adb' \
            'model-acquisition documentation omits the immutable model revision' || return 1
        require_literal "$model_doc" '08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa' \
            'model-acquisition documentation omits the exact model digest' || return 1
    done

    require_literal "$GETTING_STARTED" '### Verify a block, transaction, or reward in the explorer' \
        'desktop guide omits block-level recovery and explorer status' || return 1
    require_literal "$GETTING_STARTED" 'Explicit alternate-source views remain' \
        'desktop guide could silently blend non-canonical history' || return 1
}

factual_candidate_copy_matches_source_and_release_gates() {
    local desktop_spec_files playwright_inventory
    desktop_spec_files="$(find "$REPO_ROOT/desktop/tests" -maxdepth 1 -type f \
        -name '*.spec.ts' | wc -l | tr -d ' ')"
    assert_equals 35 "$desktop_spec_files" \
        'documented Playwright file inventory drifted from the current tree' || return 1
    require_literal "$DESKTOP_README" '486 tests in' \
        'desktop README does not carry the audited Playwright test inventory' || return 1
    require_literal "$DESKTOP_README" '35 files.' \
        'desktop README does not carry the audited Playwright file inventory' || return 1
    require_literal "$REPO_ROOT/.github/workflows/linux-candidate.yml" "= '486 tests in 35 files'" \
        'desktop UI qualification must use the same Playwright inventory as the documentation contract' || return 1
    if grep -Eq '176 tests|68[[:space:]]+native tests' "$DESKTOP_README"; then
        printf 'desktop README retains a stale hard-coded test inventory\n'
        return 1
    fi
    if [ -x "$REPO_ROOT/desktop/node_modules/.bin/playwright" ]; then
        playwright_inventory="$(
            cd "$REPO_ROOT/desktop" || exit 1
            CI='' ./node_modules/.bin/playwright test --list 2>/dev/null \
                | sed -n 's/^Total: //p' | tail -n 1
        )"
        assert_equals '486 tests in 35 files' "$playwright_inventory" \
            'desktop README Playwright inventory differs from playwright --list' || return 1
    fi

    require_literal "$REPO_ROOT/genesis.toml" \
        'community_rewards_v1_activation_height = 137146' \
        'canonical genesis no longer matches the documented activation height' || return 1
    require_literal "$CHANGELOG" 'schedules activation at block `137146`' \
        'changelog does not match the checked-in activation schedule' || return 1
    if grep -Fq 'no activation schedule' "$CHANGELOG"; then
        printf 'changelog still denies the checked-in activation schedule\n'
        return 1
    fi

    require_literal "$REPO_ROOT/crates/arc-node/src/rpc.rs" \
        'const COMMUNITY_REWARD_APPROVAL_COLLECTION_READY: bool = true;' \
        'reward approval collection is no longer source-enabled as documented' || return 1
    require_literal "$DEMO_RUNBOOK" \
        'Authenticated approval collection is implemented and tested in this source' \
        'archived demo runbook misstates candidate approval-collection readiness' || return 1
    require_literal "$DEMO_RUNBOOK" 'it is not deployed on the public v2 fleet' \
        'demo runbook confuses source readiness with public deployment' || return 1
    if grep -Fq 'Approval collection is intentionally unavailable in this candidate' \
        "$DEMO_RUNBOOK"; then
        printf 'demo runbook retains the disproven approval-collection claim\n'
        return 1
    fi

    require_literal "$RELEASE_WORKFLOW" "ubuntu_versions: '22.04 24.04 26.04'" \
        'release workflow lost the Linux x86_64 Ubuntu runtime matrix' || return 1
    require_literal "$RELEASE_WORKFLOW" "ubuntu_versions: '24.04 26.04'" \
        'release workflow lost the Linux ARM64 Ubuntu runtime matrix' || return 1
    require_literal "$ROLLOUT" 'Ubuntu 22.04, 24.04, and 26.04 containers' \
        'rollout omits a release-gated Linux x86_64 environment' || return 1
    require_literal "$ROLLOUT" 'Linux ARM64 in clean Ubuntu 24.04 and 26.04' \
        'rollout omits a release-gated Linux ARM64 environment' || return 1

    require_literal "$README" 'In the read-only 2026-08-28 public-v2 snapshot' \
        'README leaves a legacy public-v2 observation undated' || return 1
    require_literal "$GETTING_STARTED" 'That is dated public-v2' \
        'Getting Started presents a legacy snapshot as current state' || return 1
    if grep -Fq "On today's public v2 seeds" "$README" \
        || grep -Fq 'That is the current state of the testnet' "$GETTING_STARTED"; then
        printf 'active documentation retains an unpinned legacy-fleet claim\n'
        return 1
    fi
    require_literal "$STATUS_DOC" \
        '[`docs/COMMUNITY-NODE-WALKTHROUGH.md`](COMMUNITY-NODE-WALKTHROUGH.md)' \
        'archived status does not direct readers to the current gated walkthrough' || return 1
    if grep -Fq '[`docs/DEMO-RUNBOOK.md`](DEMO-RUNBOOK.md) — the current run-of-show' \
        "$STATUS_DOC"; then
        printf 'archived status still labels the public-v2 demo as current\n'
        return 1
    fi

    for literal in \
        'no older-macOS or Windows-version runtime floor is' \
        'built/packaged on macOS 15' \
        'built/packaged on GitHub `windows-latest`'
    do
        require_literal "$README" "$literal" \
            'README overstates the candidate desktop OS compatibility evidence' || return 1
    done
    require_literal "$HEADLESS" \
        'it does not claim an older' \
        'headless guide overstates macOS/Windows version compatibility' || return 1
    require_literal "$GETTING_STARTED" \
        'does not yet establish a Windows 10/11 compatibility floor' \
        'desktop guide overstates Windows version compatibility' || return 1
    if grep -Fq '| **macOS 11+' "$README" \
        || grep -Fq '| **Windows 10/11' "$README" \
        || grep -Fq '| macOS 11+' "$HEADLESS" \
        || grep -Fq '### Windows 10 / 11' "$GETTING_STARTED"; then
        printf 'active documentation retains an untested OS-version support claim\n'
        return 1
    fi

    if grep -Ei 'use at least 16 GB|with at least 16 GB' \
        "$README" "$HEADLESS" "$GETTING_STARTED" \
        "$REPO_ROOT/docs/PRODUCTION-RECOVERY-AUDIT-2026-08-26.md"; then
        printf 'active documentation promotes an unvalidated 16 GB minimum\n'
        return 1
    fi
    for file in \
        "$README" \
        "$HEADLESS" \
        "$GETTING_STARTED" \
        "$REPO_ROOT/docs/PRODUCTION-RECOVERY-AUDIT-2026-08-26.md"
    do
        contains_hardware_evidence_boundary < "$file" || {
            printf 'hardware guide does not state the evidence boundary: %s\n' "$file"
            return 1
        }
    done
}

hardened_canary_and_vault_commands_match_current_parsers() {
    local file help option
    for literal in \
        'FileVault-protected directory' \
        'dedicated AES-256 encrypted APFS image' \
        'Encryption = AES-256' \
        'Properties.Encrypted = 1' \
        'An unencrypted host must never stage the artifact outside that mounted volume'
    do
        require_literal "$ROLLOUT" "$literal" \
            'signing-key backup runbook omits its encrypted-at-rest staging boundary' \
            || return 1
    done
    for literal in \
        'commands below assume that `HOME` is protected by FileVault' \
        'FileVault-disabled operator host' \
        'dedicated encrypted APFS sparsebundle boundary' \
        '`HOME`, `TMPDIR`, and' \
        '`RUNNER_TEMP`'
    do
        require_literal "$CANARY_RUNBOOK" "$literal" \
            'macOS canary runbook omits its encrypted-at-rest boundary' \
            || return 1
    done
    help="$(python3 "$CANARY_HELPER" plan --help)" || return 1
    for option in \
        --raw-actions-zip --model --expected-commit --expected-run-id \
        --expected-run-attempt --expected-artifact-id --curl --curl-sha256 \
        --ca-bundle --ca-bundle-sha256
    do
        printf '%s\n' "$help" | grep -Fq -- "$option" || {
            printf 'canary parser omits documented option: %s\n' "$option"
            return 1
        }
        require_literal "$CANARY_RUNBOOK" "$option" \
            'canary runbook omits required parser option' || return 1
    done
    require_literal "$CANARY_RUNBOOK" '/private/etc/ssl/cert.pem' \
        'canary runbook does not use the normalized protected macOS CA path' || return 1
    if grep -Eq -- '--candidate-dir|--expected-artifact-digest|--expected-archive-sha256' \
        "$CANARY_RUNBOOK"; then
        printf 'canary runbook retains an option removed from the hardened parser\n'
        return 1
    fi

    help="$(python3 "$VAULT_HELPER" restore --help)" || return 1
    for option in \
        --raw-actions-zip --pretag-run-id --pretag-run-attempt \
        --pretag-artifact-id --curl --curl-sha256 --ca-bundle \
        --ca-bundle-sha256
    do
        printf '%s\n' "$help" | grep -Fq -- "$option" || {
            printf 'vault restore parser omits documented option: %s\n' "$option"
            return 1
        }
        require_literal "$ROLLOUT" "$option" \
            'validator rollout omits required vault proof option' || return 1
    done
    help="$(python3 "$VAULT_HELPER" install --help)" || return 1
    for option in \
        --legacy-maintenance-evidence-bundle \
        --legacy-maintenance-evidence-bundle-sidecar \
        --legacy-maintenance-evidence-bundle-sha256 \
        --legacy-maintenance-boundary \
        --legacy-maintenance-boundary-sidecar \
        --legacy-maintenance-boundary-sha256 \
        --ssh-identity --ssh-identity-sha256
    do
        printf '%s\n' "$help" | grep -Fq -- "$option" || {
            printf 'vault install parser omits documented option: %s\n' "$option"
            return 1
        }
        require_literal "$ROLLOUT" "$option" \
            'validator rollout omits required vault install option' || return 1
        require_literal "$RECOVERY_README" "$option" \
            'recovery README omits required vault install option' || return 1
    done
    if grep -Eq -- '--use-ssh-agent|--arc-cli-build-metadata|--arc-cli-sha256|--genesis-sha256' \
        "$ROLLOUT"; then
        printf 'validator rollout retains a removed vault/agent option\n'
        return 1
    fi
    require_literal "$VAULT_HELPER" \
        'arc.validator-vault.offline-stop-evidence.v2' \
        'validator vault helper no longer requires the reviewed offline-stop schema' || return 1
    for file in "$ROLLOUT" "$RECOVERY_README" "$PRODUCTION_RECOVERY_AUDIT"; do
        require_literal "$file" \
            'arc.validator-vault.offline-stop-evidence.v2' \
            'operator documentation drifted from the reviewed offline-stop schema' || return 1
        if grep -Fq 'arc.validator-vault.offline-stop-evidence.v1' "$file"; then
            printf 'operator documentation retains retired offline-stop schema v1: %s\n' "$file"
            return 1
        fi
    done
}

recovery_archive_commands_are_exact_and_resumable() {
    local help file literal
    help="$("$ARCHIVE_TOOL" help)" || return 1
    for literal in \
        'export ARC_RECOVERY_PYTHON_PATH=/usr/bin/python3.12' \
        'test ! -L "$ARC_RECOVERY_PYTHON_PATH"' \
        'export ARC_RECOVERY_GH_PATH=' \
        'export ARC_RECOVERY_GH_SHA256=' \
        'export ARC_RECOVERY_GITHUB_LOGIN=FerrumVir' \
        '--validator-install-receipt' '--vault-restore-receipt' \
        '--finalization-intent' '--work-root'
    do
        printf '%s\n' "$help" | grep -Fq -- "$literal" || {
            printf 'archive help omits hardened executable contract: %s\n' "$literal"
            return 1
        }
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits hardened executable contract' || return 1
    done
    if grep -Fqx 'export ARC_RECOVERY_PYTHON_PATH=/usr/bin/python3' \
        "$RECOVERY_README" "$ARCHIVE_TOOL" "$ROLLOUT"; then
        printf 'operator docs still export the symlink-prone unversioned Python path\n'
        return 1
    fi
    for literal in \
        '--drive-archive-seal-prefreeze' \
        '--github-gist-write-canary' \
        'GET /gists/{id}/{revision}' \
        'github-gist-write-canary.json' \
        '--rollback-journal /secure/operator/rollback-final-rollout' \
        '--reward-evidence-output /secure/operator/recovery-v3.reward-evidence.json'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits final archive/cutover input' || return 1
    done
    for literal in \
        '--drive-archive-seal-prefreeze' '--github-gist-write-canary' '--rollback-journal' \
        '--reward-evidence-output' 'ARC_RECOVERY_GH_SHA256' \
        'continuity_safety_margin=128' 'global_absence_claimed=false'
    do
        require_literal "$ROLLOUT" "$literal" \
            'top-level rollout omits required final archive/cutover contract' || return 1
    done
    for file in "$RECOVERY_README" "$ROLLOUT"; do
        for literal in \
            '1.24.0-2ubuntu7.17' \
            '1f16b72bea2f44e5d04fe6cf9e3e4b0dec53a82c50c7c1533c302a8ecaeccacf' \
            'arc-rpc-filter' 'auth_request' 'admin off' '`forward_auth`' \
            'held' 'stopped' 'disabled'
        do
            require_literal "$file" "$literal" \
                'operator docs omit the exact nginx/Caddy security boundary' || return 1
        done
    done

    for literal in \
        '--sample-legacy-public-height-output "$legacy_public_height_receipt"' \
        'scripts/release/select-pretag-artifacts.py' \
        'scripts/release/verify-pretag-run-and-artifacts.sh' \
        'scripts/release/materialize-pretag-artifacts.py' \
        'arc.recovery.pretag-artifact-input-set.v1' \
        '/etc/ssl/certs/ca-certificates.crt' \
        '527fbf917c39189a1e3b31d34fa955601680b2d5c8055d2a87b8b9588dec7bb9' \
        'b7105518e3ed1c0761f232e44fc09345535533c9cb0abf0e12809416c7ac64d9' \
        'offline_signer "$signing_binary" recovery sign' \
        'offline_signer "$arc_node_linux" recovery verify' \
        '/proc/self/fd/9 --config /proc/self/fd/8' \
        '--expected-prearchive-rollout-sha256' \
        '--output "$finalizer_attempt"'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits an exact protected materialization/finalization command' \
            || return 1
    done
    python3 - "$RECOVERY_README" <<'PY' || return 1
import pathlib
import re
import sys

text = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
start = text.index("scripts/recovery/archive-fleet-to-drive.sh prepare-writers")
end = text.index("Install the restored keys only after that successful capture.", start)
capture = text[start:end]
calls = [
    match.start()
    for match in re.finditer(
        re.escape("scripts/recovery/archive-fleet-to-drive.sh capture \\"), capture
    )
]
if len(calls) != 2:
    raise SystemExit("recovery README must contain exactly one capture plan and one capture execute call")
nonce = capture.index('legacy_height_attempt_nonce="$(')
receipt = capture.index('legacy_public_height_receipt="/secure/operator/legacy-public-height.')
authorization = capture.index('ARC_RECOVERY_FREEZE_GO="FREEZE $freeze_sha256 CAPTURE $capture_id"')
execute = capture.index("    --execute", calls[1])
sealed_hash = capture.index('legacy_public_height_sha256="$(arc_sha256 "$legacy_public_height_receipt")"')
if not nonce < receipt < calls[0] < authorization < calls[1] < execute < sealed_hash:
    raise SystemExit("late public-height receipt plan/execute/hash order differs")
flag = '--sample-legacy-public-height-output "$legacy_public_height_receipt"'
if capture.count(flag) != 2 or flag not in capture[calls[0]:authorization] or flag not in capture[calls[1]:execute]:
    raise SystemExit("capture plan and execute must share the exact late-sample output path")
if "scripts/recovery/legacy-public-height.py sample" in capture:
    raise SystemExit("recovery README samples public height before capture prerequisites")
for statement in (
    "do not sample it here",
    "execute phase samples only after the slow inspector, Drive, and live-",
    "observation prerequisites, immediately before the authenticated cross-proof",
):
    if statement not in capture:
        raise SystemExit(f"recovery README omits late-sampling timing contract: {statement}")
PY
    for literal in \
        '/secure/operator/arc-offline-stop-evidence.json' \
        '/secure/operator/arc-validator-maintenance-ed25519' \
        '/secure/operator/VALIDATOR-KEY-INSTALL-RECEIPT.json' \
        '/secure/operator/arc-recovery-final.lock.json'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits a canonical operator path' || return 1
        require_literal "$ROLLOUT" "$literal" \
            'validator rollout omits a canonical operator path' || return 1
    done
    if grep -Eq '/secure/operator/(offline-stop-evidence\.json|arc-validator-key-install\.json|id_arc_recovery_ed25519|arc-recovery\.final(\.lock)?\.json)' \
        "$RECOVERY_README" "$ROLLOUT"; then
        printf 'operator runbooks retain a contradictory pre-normalization path\n'
        return 1
    fi
}

operator_recovery_commands_are_linux_pinned_and_ordered() {
    local file literal pair count line previous audit_block handoff_help handoff_section
    local public_truth_help public_truth_section option obsolete

    (
        local procedure_file rollout_file
        procedure_file="$(mktemp)" || exit 1
        rollout_file="$(mktemp)" || exit 1
        trap 'rm -f -- "$procedure_file" "$rollout_file"' EXIT
        python3 - "$RECOVERY_README" "$procedure_file" <<'PY' || exit 1
import pathlib
import re
import sys

source = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
begin = "<!-- BEGIN EXECUTABLE PRODUCTION RECOVERY PROCEDURE -->"
end = "<!-- END EXECUTABLE PRODUCTION RECOVERY PROCEDURE -->"
if source.count(begin) != 1 or source.count(end) != 1:
    raise SystemExit("executable production procedure markers are absent or duplicated")
region = source.split(begin, 1)[1].split(end, 1)[0]
blocks = []
inside = False
current = []
for line in region.splitlines():
    if line == "```bash":
        if inside:
            raise SystemExit("nested bash fence in executable production procedure")
        inside = True
        current = []
    elif line == "```" and inside:
        inside = False
        blocks.append("\n".join(current) + "\n")
    elif inside:
        current.append(line)
if inside or not blocks:
    raise SystemExit("unterminated or empty executable production procedure")
embedded_python = 0
for block_index, block in enumerate(blocks):
    lines = block.splitlines()
    cursor = 0
    while cursor < len(lines):
        if re.search(r"<<'PY'\s*$", lines[cursor]):
            try:
                end_cursor = lines.index("PY", cursor + 1)
            except ValueError:
                raise SystemExit(f"unclosed embedded Python in bash block {block_index}") from None
            compile(
                "\n".join(lines[cursor + 1 : end_cursor]) + "\n",
                f"executable-runbook-block-{block_index}-python-{cursor}",
                "exec",
            )
            embedded_python += 1
            cursor = end_cursor
        cursor += 1
required_embedded_python = {
    "create-only canonical installer":
        '"$ARC_RECOVERY_PYTHON_PATH" -I - "$completed_path" "$canonical_path" <<\'PY\'',
    "CMS rewrap verifier":
        '"$protected_main_sha" "$cms_path" "$rewrap_receipt" <<\'PY\'',
    "legacy validator-set installer":
        '"$legacy_source" "$legacy_validator_set" <<\'PY\'',
    "reference snapshot/WAL verifier":
        '"$reference_snapshot_size" "$reference_snapshot_sha256" <<\'PY\'',
    "final macOS artifact handoff builder":
        '"$pretag_run_attempt" <<\'PY\'',
    "native macOS encrypted mount verifier":
        '"$(/usr/bin/id -u)" <<\'PY\'',
    "native macOS handoff extractor":
        '"$ARC_MACOS_PROTECTED_MAIN_SHA" <<\'PY\'',
    "historical macOS canary root verifier":
        '"$ARC_MACOS_OLD_CANARY_SHA" <<\'PY\'',
    "final macOS acceptance verifier":
        '"$ARC_MACOS_FINAL_ARCHIVE_SHA256" <<\'PY\'',
    "Lima macOS receipt importer":
        '"$macos_canary_acceptance" <<\'PY\'',
    "prearchive source-lock verifier":
        '"$prearchive_output" "$PWD/scripts/recovery" "$protected_main_sha" <<\'PY\'',
    "legacy WAL policy reader":
        '/usr/bin/python3.12 -I - "$final_manifest" <<\'PY\'',
    "published-acceptance artifact extractor":
        '"$published_acceptance_root" <<\'PY\'',
    "native release-asset metadata reader":
        '"$ARC_DESKTOP_RELEASE_BINDING" "$asset_name" <<\'PY\'',
    "packaged evidence durability sealer":
        '"$packaged_appimage_evidence" "$macos_package_evidence" <<\'PY\'',
}
for purpose, marker in required_embedded_python.items():
    if region.count(marker) != 1:
        raise SystemExit(
            f"embedded Python for {purpose} is absent or duplicated: {marker}"
        )
if embedded_python != len(required_embedded_python):
    raise SystemExit(
        "compiled embedded Python inventory contains an unreviewed or missing program: "
        f"expected {len(required_embedded_python)}, got {embedded_python}"
    )
pathlib.Path(sys.argv[2]).write_text(
    "#!/usr/bin/env bash\n" + "\n".join(blocks), encoding="utf-8"
)

combined = "\n".join(blocks)
if not combined.startswith("set -Eeuo pipefail\n"):
    raise SystemExit("executable production procedure does not enable nounset first")
signer_start_marker = "offline_signer_python='"
signer_end_marker = "'\noffline_signer()"
if combined.count(signer_start_marker) != 1 or combined.count(signer_end_marker) != 1:
    raise SystemExit("offline signer Python assignment is absent or duplicated")
signer_source = combined.split(signer_start_marker, 1)[1].split(signer_end_marker, 1)[0]
compile(signer_source, "executable-runbook-offline-signer", "exec")

def undefined_before_definition(program):
    defined = {
        "BASH_VERSION", "HOME", "IFS", "OLDPWD", "OPTARG", "OPTIND",
        "PPID", "PWD", "RANDOM", "SECONDS", "UID", "EUID",
    }
    single_quoted = False
    heredoc = None
    undefined = []
    for line_number, original in enumerate(program.splitlines(), 1):
        if heredoc is not None:
            if original == heredoc:
                heredoc = None
            continue
        if original.lstrip().startswith("#"):
            continue
        visible = []
        escaped = False
        for character in original:
            if escaped:
                visible.append(" ")
                escaped = False
            elif character == "\\" and not single_quoted:
                visible.append(" ")
                escaped = True
            elif character == "'":
                single_quoted = not single_quoted
                visible.append(" ")
            elif single_quoted:
                visible.append(" ")
            else:
                visible.append(character)
        shell = "".join(visible)
        references = []
        for match in re.finditer(
            r"\$(?:\{[#!]?(?P<braced>[A-Za-z_][A-Za-z0-9_]*)[^}]*\}|(?P<plain>[A-Za-z_][A-Za-z0-9_]*))",
            shell,
        ):
            references.append(match.group("braced") or match.group("plain"))
        for name in references:
            if name not in defined:
                undefined.append((line_number, name, original.strip()))

        assignment = re.match(
            r"\s*(?:(?:export|readonly)\s+)?([A-Za-z_][A-Za-z0-9_]*)=", shell
        )
        if assignment:
            defined.add(assignment.group(1))
        loop = re.search(r"\bfor\s+([A-Za-z_][A-Za-z0-9_]*)\s+in\b", shell)
        if loop:
            defined.add(loop.group(1))
        read = re.search(r"\bread(?:\s+-[A-Za-z]+)*\s+([^;<>&|]+)", shell)
        if read:
            for token in read.group(1).split():
                if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", token):
                    defined.add(token)
        local = re.search(r"\blocal\s+(.+)", shell)
        if local:
            for token in local.group(1).split():
                name = token.split("=", 1)[0]
                if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name):
                    defined.add(name)
        marker = re.search(
            r"<<-?\s*(['\"]?)([A-Za-z_][A-Za-z0-9_]*)\1", original
        )
        if marker:
            heredoc = marker.group(2)
    if single_quoted or heredoc is not None:
        raise SystemExit("static nounset audit encountered an unterminated quote or heredoc")
    return undefined

undefined = undefined_before_definition(combined)
if undefined:
    details = "; ".join(
        f"line {line}: ${name} in {source!r}" for line, name, source in undefined
    )
    raise SystemExit(f"shell variable used before definition under set -u: {details}")

assignment = "protected_main_sha='<exact 40-character protected-main SHA after merge>'"
if combined.count(assignment) != 1:
    raise SystemExit("protected-main assignment is absent or duplicated")
mutated = combined.replace(assignment, "# mutation: assignment removed", 1)
if not any(name == "protected_main_sha" for _line, name, _source in undefined_before_definition(mutated)):
    raise SystemExit("definition-before-use audit false-passed its protected-main mutation")

def one(marker):
    matches = [(index, block) for index, block in enumerate(blocks) if marker in block]
    if len(matches) != 1:
        raise SystemExit(f"expected one cohesive bash block for {marker!r}, got {len(matches)}")
    return matches[0]

def require(block, marker, *tokens):
    start = block.find(marker)
    if start < 0:
        raise SystemExit(f"command marker is absent: {marker}")
    command = block[start:]
    for token in tokens:
        if token not in command:
            raise SystemExit(f"{marker} command omits cohesive token: {token}")

def require_order(block, *tokens):
    positions = [block.find(token) for token in tokens]
    if any(position < 0 for position in positions) or positions != sorted(positions):
        raise SystemExit(f"cohesive command order differs: {tokens!r}")

initial = one("scripts/release/materialize-pretag-artifacts.py")
restore = one("scripts/release/restore-validator-vault.py restore")
capture = one("scripts/recovery/archive-fleet-to-drive.sh prepare-writers")
install = one("scripts/release/restore-validator-vault.py install")
export = one('"$arc_node_linux" recovery export')
sign = one('offline_signer "$signing_binary" recovery sign')
verify = one('offline_signer "$arc_node_linux" recovery verify')
macos_handoff = one("# BEGIN LIMA FINAL MACOS CANARY HANDOFF STAGE")
prearchive = one("scripts/recovery/build-production-manifest.py prearchive")
archive = one("scripts/recovery/archive-fleet-to-drive.sh seal \\")
downloads = one('\ndownload_root="$(\n')
finalize = one("scripts/recovery/build-production-manifest.py finalize")
frontend = one("scripts/recovery/recovery_rollout.py frontend-config")
macos_transfer = one("# BEGIN NATIVE MACOS CANARY TRANSFER")
lima_canary_import = one(
    "# BEGIN LIMA ROOT SHELL REVALIDATION AND MACOS RECEIPT IMPORT"
)
ordered = [initial[0], restore[0], capture[0], install[0], export[0], sign[0],
           verify[0], macos_handoff[0], macos_transfer[0],
           lima_canary_import[0], prearchive[0], archive[0], downloads[0],
           finalize[0], frontend[0]]
if ordered != sorted(ordered) or len(set(ordered)) != len(ordered):
    raise SystemExit("executable production bash blocks are absent or out of mandatory order")

require(
    initial[1], "arc_install_or_reuse_exact() {",
    "arc_git() {", "GIT_CONFIG_NOSYSTEM=1", "arc_git clone", "checkout --detach", "diff-index --quiet HEAD --",
    "status --porcelain=v1 --untracked-files=all", "validator-vault-rewrap.yml",
    "expected exactly one live exact-run rewrap artifact", "os.O_EXCL | os.O_NOFOLLOW",
    'test "$artifact_size" -le 4294967296',
    '/usr/bin/head --bytes="$((artifact_size + 1))"',
    "canonical_receipt", 'payloads["REWRAP-RECEIPT.json"] != canonical_receipt',
    'create(receipt_output, payloads["REWRAP-RECEIPT.json"])', "cms_sha256=\"$(",
    "os.O_RDONLY | os.O_NOFOLLOW",
    "canonical output exists with different bytes; preserve both and stop",
)
require(
    restore[1], "scripts/release/restore-validator-vault.py restore",
    '--cms "$cms_path"', '--expected-cms-sha256 "$cms_sha256"',
    '--rewrap-receipt "$rewrap_receipt"', '--source-main-sha "$protected_main_sha"',
    '--raw-actions-zip "$pretag_raw_root/headless-linux-x86_64/actions.zip"',
    '--pretag-run-id "$pretag_run_id"', '--pretag-run-attempt "$pretag_run_attempt"',
    '--pretag-artifact-id "$pretag_linux_x86_64_artifact_id"',
    '--restore-certificate /secure/operator/restore.cert.pem',
    '--restore-private-key /secure/operator/restore.key.pem',
    '--output-dir /secure/operator/arc-v0.8-validator-restore',
)
require(
    install[1], "scripts/release/restore-validator-vault.py install",
    '--legacy-maintenance-evidence-bundle "$legacy_maintenance_evidence_bundle"',
    '--legacy-maintenance-evidence-bundle-sidecar "$legacy_maintenance_evidence_bundle_sidecar"',
    '--legacy-maintenance-evidence-bundle-sha256 "$legacy_maintenance_evidence_bundle_sha256"',
    '--legacy-maintenance-boundary "$legacy_maintenance_boundary"',
    '--legacy-maintenance-boundary-sidecar "$legacy_maintenance_boundary_sidecar"',
    '--legacy-maintenance-boundary-sha256 "$legacy_maintenance_boundary_sha256"',
    '--offline-stop-evidence "$offline_stop_evidence"',
    '--offline-stop-evidence-sidecar "$offline_stop_evidence_sidecar"',
    '--offline-stop-evidence-sha256 "$offline_stop_evidence_sha256"',
    '--known-hosts "$known_hosts"', '--known-hosts-sha256 "$known_hosts_sha256"',
    '--ssh-identity "$ssh_identity"', '--ssh-identity-sha256 "$ssh_identity_sha256"',
    '--receipt-output /secure/operator/VALIDATOR-KEY-INSTALL-RECEIPT.json',
)
require(
    export[1], "canonical_source_preselection=/secure/operator/canonical-source-preselection.json",
    "scripts/recovery/build-production-manifest.py select-source",
    '--legacy-maintenance-evidence-bundle "$legacy_maintenance_evidence_bundle"',
    '--legacy-maintenance-boundary "$legacy_maintenance_boundary"',
    '--output "$canonical_source_preselection"',
    "reference_source_consensus_round=\"$(/usr/bin/jq -er",
    "reference_block_height=\"$(/usr/bin/jq -er",
    'test "$transition_height" -eq "$((reference_block_height + 1))"',
    'test "$reference_block_height" -le "$observed_cutoff_height"',
    'test "$reopening_floor_height" -eq "$((observed_cutoff_height + 128))"',
    'reference_pair="$(/usr/bin/mktemp -d',
    '"$scp_tool" -q -B -i "$ssh_identity"',
    '"state.wal": (int(sys.argv[2]), sys.argv[3])',
    '"state.snapshot.lz4": (int(sys.argv[4]), sys.argv[5])',
    "8fac459a8de0164b28e30d3f67adf6aefe01054912a3d1ae5c53765e59935a90",
    "d300a2bb8dbe7f6da9596b550f31efd36eb842a1861e294c25740a19c8e3bc6d",
    '"$arc_node_linux" recovery export',
    'candidate_attempt_root="$(', '--output "$candidate_attempt"',
    'arc_install_or_reuse_exact "$candidate_attempt" "$candidate_checkpoint"',
    'candidate_checkpoint_sha256="$(arc_sha256 "$candidate_checkpoint")"',
    '--source-consensus-round "$reference_source_consensus_round"',
)
require_order(
    export[1],
    "scripts/recovery/build-production-manifest.py select-source",
    'reference_pair="$(/usr/bin/mktemp -d',
    '"$scp_tool" -q -B -i "$ssh_identity"',
    'candidate_attempt_root="$(',
    '"$arc_node_linux" recovery export',
    'chmod 0400 "$candidate_attempt"',
    'arc_install_or_reuse_exact "$candidate_attempt" "$candidate_checkpoint"',
)
require(
    sign[1], "unset GH_TOKEN", 'signing_unshare=/usr/bin/unshare',
    '"$signing_unshare" --net --', 'interfaces != {"lo"}',
    'with os.scandir("/proc/self/fd") as entries:',
    'os.close(descriptor)', 'if error.errno != errno.EBADF:',
    'offline_signer "$signing_binary" recovery inspect',
    'offline_signer "$signing_binary" recovery sign',
    'signing_attempt_root="$(',
    'outgoing_checkpoint="$signing_attempt_root/candidate.signed-$((index + 1)).arcchkpt"',
    'arc_install_or_reuse_exact "$incoming_checkpoint" "$recovery_checkpoint"',
)
require(
    macos_handoff[1], "# BEGIN LIMA FINAL MACOS CANARY HANDOFF STAGE",
    'macos_final_handoff_source="$pretag_raw_root/headless-macos-arm64/actions.zip"',
    'macos_final_handoff_root="/var/tmp/arc-macos-final-canary-v0.8.0-$protected_main_sha"',
    '"schema": "arc.recovery.macos-final-canary-handoff.v1"',
    'selection["artifacts"]["macos-arm64"]["headless"]',
    'os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow',
    'os.fchmod(destination_fd, 0o755)',
    'root:root:755:1', 'root:root:444:1',
    'FINAL-CANARY-HANDOFF.json', 'SHA256SUMS',
)
require(
    macos_transfer[1], "# BEGIN NATIVE MACOS CANARY TRANSFER",
    "set -Eeuo pipefail", 'test "$(/usr/bin/uname -s)" = Darwin',
    'test "$(/usr/bin/uname -m)" = arm64', 'test "$(/usr/bin/id -u)" -ne 0',
    "ARC_MACOS_PROTECTED_CHECKOUT='<absolute protected-main checkout on the canary Mac>'",
    'case "$ARC_MACOS_PROTECTED_CHECKOUT" in /*)',
    "ARC_MACOS_OLD_CANARY_SHA='c5ca31acecd0a48dd49c9236040dda442abe29a8'",
    "ARC_MACOS_SECURE_IMAGE='<absolute pre-provisioned encrypted APFS sparsebundle path>'",
    "ARC_MACOS_SECURE_HOME='<absolute mounted APFS canary home path>'",
    'arc_require_macos_secure_canary_mount() {',
    'image.get("image-encrypted") is not True',
    'image.get("image-type") != "sparse bundle disk image"',
    'disk.get("FilesystemType") != "apfs"',
    'disk.get("DeviceNode") != mounts[0].get("dev-entry")',
    'ARC_MACOS_FINAL_INPUT_ROOT="$ARC_MACOS_SECURE_HOME/.arc-pretag-community-canary-input-v0.8.0-$ARC_MACOS_PROTECTED_MAIN_SHA"',
    'ARC_MACOS_OLD_CANARY_ROOT="$ARC_MACOS_USER_HOME/.arc-pretag-community-canary"',
    'ARC_MACOS_FINAL_CANARY_ROOT="$ARC_MACOS_SECURE_HOME/.arc-pretag-community-canary-v0.8.0-$ARC_MACOS_PROTECTED_MAIN_SHA"',
    'ARC_MACOS_PRIVATE_TMP="$ARC_MACOS_SECURE_HOME/.arc-pretag-community-canary-tmp-v0.8.0-$ARC_MACOS_PROTECTED_MAIN_SHA"',
    'HOME="$ARC_MACOS_SECURE_HOME"', 'TMPDIR="$ARC_MACOS_PRIVATE_TMP"',
    'RUNNER_TEMP="$ARC_MACOS_PRIVATE_TMP"',
    'macos_final_handoff_guest="/var/tmp/arc-macos-final-canary-v0.8.0-$ARC_MACOS_PROTECTED_MAIN_SHA"',
    '"$ARC_OPERATOR_LIMA_INSTANCE:$macos_final_handoff_guest/headless-macos-arm64-actions.zip"',
    '"schema", "repository", "commit", "run_id", "run_attempt"',
    'ARC_MACOS_FINAL_ARTIFACT_DIGEST ARC_MACOS_FINAL_ARCHIVE_SHA256',
    '"$macos_canary_helper" status --root "$ARC_MACOS_OLD_CANARY_ROOT"',
    '"$macos_canary_helper" stop --root "$ARC_MACOS_OLD_CANARY_ROOT"',
    '"$macos_canary_helper" cleanup --root "$ARC_MACOS_OLD_CANARY_ROOT"',
    'test "$old_canary_status_rc" -eq 3',
    '/usr/sbin/lsof -nP -a -iTCP:19944 -sTCP:LISTEN',
    'macos_final_model="$ARC_MACOS_FINAL_INPUT_ROOT/llama-2-7b-chat.Q4_K_M.gguf"',
    '/bin/cp -p "$macos_old_model" "$macos_final_model"',
    'macos_final_model_destination="$ARC_MACOS_FINAL_CANARY_ROOT/model/llama-2-7b-chat.Q4_K_M.gguf"',
    '/bin/mv "$macos_final_model" "$macos_final_model_destination"',
    'macos_final_model="$macos_final_model_destination"',
    'arc_macos_secure_canary plan',
    'arc_macos_secure_canary install',
    'arc_macos_secure_canary start --root "$ARC_MACOS_FINAL_CANARY_ROOT"',
    'arc_macos_secure_canary status --root "$ARC_MACOS_FINAL_CANARY_ROOT"',
    'arc_macos_secure_canary accept --root "$ARC_MACOS_FINAL_CANARY_ROOT"',
    'macos_canary_acceptance_source="$ARC_MACOS_FINAL_CANARY_ROOT/evidence/ACCEPTED.json"',
    '"artifact_digest": artifact_digest', '"archive_sha256": archive_sha256',
    'final macOS acceptance does not bind the exact root/artifact tuple',
    'ARC_CANARY_TRANSFER_PARENT="$ARC_MACOS_SECURE_HOME/.arc-recovery-transfer"',
    'ARC_CANARY_TRANSFER_ROOT="$ARC_CANARY_TRANSFER_PARENT/v0.8.0-$ARC_MACOS_PROTECTED_MAIN_SHA"',
    'lima_canary_drop_root=/var/tmp/arc-macos-canary-import-v0.8.0',
    '"$ARC_LIMACTL" copy --backend=scp',
)
if macos_transfer[1].count('--model "$macos_final_model"') != 2:
    raise SystemExit("final canary does not use its encrypted model input exactly twice")
if '--model "$macos_old_model"' in macos_transfer[1]:
    raise SystemExit("final canary still consumes the model directly from unencrypted real HOME")
require_order(
    macos_transfer[1],
    '"$ARC_LIMACTL" copy --backend=scp',
    '"$macos_canary_helper" status --root "$ARC_MACOS_OLD_CANARY_ROOT"',
    '"$macos_canary_helper" stop --root "$ARC_MACOS_OLD_CANARY_ROOT"',
    '"$macos_canary_helper" cleanup --root "$ARC_MACOS_OLD_CANARY_ROOT"',
    'test "$old_canary_status_rc" -eq 3',
    '/bin/cp -p "$macos_old_model" "$macos_final_model"',
    'arc_macos_secure_canary plan',
    '/bin/mv "$macos_final_model" "$macos_final_model_destination"',
    'arc_macos_secure_canary install',
    'arc_macos_secure_canary start --root "$ARC_MACOS_FINAL_CANARY_ROOT"',
    'arc_macos_secure_canary status --root "$ARC_MACOS_FINAL_CANARY_ROOT"',
    'arc_macos_secure_canary accept --root "$ARC_MACOS_FINAL_CANARY_ROOT"',
    'macos_canary_acceptance_source="$ARC_MACOS_FINAL_CANARY_ROOT/evidence/ACCEPTED.json"',
    'lima_canary_drop_root=/var/tmp/arc-macos-canary-import-v0.8.0',
)
if 'macos_canary_acceptance_source="$HOME/.arc-pretag-community-canary/' in macos_transfer[1]:
    raise SystemExit("final canary acceptance still reads the historical default root")
require(
    lima_canary_import[1],
    "# BEGIN LIMA ROOT SHELL REVALIDATION AND MACOS RECEIPT IMPORT",
    "set -Eeuo pipefail", 'test "$(/usr/bin/uname -s)" = Linux',
    'test "$(/usr/bin/uname -m)" = x86_64', 'test "$(/usr/bin/id -u)" = 0',
    ': "${operator_checkout:?the original Lima root shell was lost}"',
    'lima_canary_drop_root=/var/tmp/arc-macos-canary-import-v0.8.0',
    'macos_canary_acceptance=/secure/operator/MACOS-CANARY-ACCEPTANCE.json',
    "os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow",
    "or (final_stat.st_uid, final_stat.st_gid) != (0, 0)",
)
if "/Users/" in lima_canary_import[1]:
    raise SystemExit("Lima canary importer reads a macOS shared-mount path")

for token in (
    "pretag_gh_token", "owner_recovery_gh_token", "release_gh_token", "frontend_gh_token",
    "post_release_gh_token", "public_truth_gh_token",
):
    if f'{token}="$(' not in combined or f"unset {token}" not in combined:
        raise SystemExit(f"GitHub phase token is not acquired and cleared: {token}")
if combined.count('"$ARC_RECOVERY_GH_PATH" auth token --hostname github.com') != 6:
    raise SystemExit("GitHub token discovery is not exactly one call per authority phase")
if re.search(
    r'(?m)^\s*(?:GH_TOKEN="[^"]+"\s+)?"\$ARC_RECOVERY_GH_PATH"\s+(api|workflow|pr)\b',
    combined,
):
    raise SystemExit("GitHub API or mutation bypasses invocation-scoped arc_scoped_gh")
if "export GH_TOKEN" in combined or 'GH_TOKEN="$GH_TOKEN"' in combined:
    raise SystemExit("executable recovery procedure retains ambient GitHub authority")
if re.search(r'https://[^\s]*\$(?:GH_TOKEN|[A-Za-z_]+_gh_token)', combined):
    raise SystemExit("GitHub token is interpolated into a URL")
require_order(
    sign[1],
    'offline_signer "$signing_binary" recovery inspect',
    'offline_signer "$signing_binary" recovery sign',
    'arc_install_or_reuse_exact "$incoming_checkpoint" "$recovery_checkpoint"',
)
require(
    prearchive[1], "prearchive_output=/secure/operator/arc-recovery.prearchive.json",
    'prearchive_result="$(',
    '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/build-production-manifest.py prearchive',
    'production_stage_root=/secure/operator/production-input-stage-v0.8.0',
    '--stage-root "$production_stage_root"',
    '--canonical-source-preselection "$canonical_source_preselection"',
    '--source-snapshot "$reference_pair/state.snapshot.lz4"',
    '--source-wal "$reference_pair/state.wal"',
    'prearchive_existing=0', 'elif [ "$prearchive_existing" = 3 ]; then',
    'builder.load_private_rollout(manifest_path)',
    'with builder.stable_artifact_identity_window(value):',
    'partial prearchive output/stage set exists',
    'locked_sha256="$(', '"${prearchive_output##*/}"',
)
if prearchive[1].count('locked_sha256="$(') != 2:
    raise SystemExit("prearchive new/reuse branches do not both define locked_sha256")
if archive[1].count(
    '--validator-public-keys /secure/operator/production-input-stage-v0.8.0/validator-public-keys.json'
) != 2:
    raise SystemExit("archive plan/execute do not both use the staged validator-public-key bytes")
if archive[1].count(
    '--validator-install-receipt /secure/operator/production-input-stage-v0.8.0/private/VALIDATOR-KEY-INSTALL-RECEIPT.json'
) != 2 or archive[1].count(
    '--vault-restore-receipt /secure/operator/production-input-stage-v0.8.0/private/VALIDATOR-VAULT-RESTORE-RECEIPT.json'
) != 2:
    raise SystemExit("archive plan/execute do not both use the staged private receipt bytes")
require(
    downloads[1], 'download_root="$(',
    '/usr/bin/mktemp -d "/secure/operator/downloaded.$capture_id.XXXXXXXX"',
    'set -o noclobber', '--count=16777217',
)
require(
    finalize[1], 'final_manifest=/secure/operator/arc-recovery-final.lock.json',
    '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/build-production-manifest.py finalize',
    '--complete "$download_root/COMPLETE.json"',
    '--archive-manifest "$download_root/ARCHIVE-MANIFEST.json"',
    '--archive-manifest-sidecar "$download_root/ARCHIVE-MANIFEST.json.sha256"',
    '--sha256sums "$download_root/SHA256SUMS"',
    '--drive-archive-seal-prefreeze "$download_root/drive-archive-seal-prefreeze.json"',
    '--drive-archive-seal-attempt "$download_root/drive-archive-seal-attempt.json"',
    '--github-gist-write-canary "$download_root/github-gist-write-canary.json"',
    '--output "$finalizer_attempt"',
    'finalizer_attempt_root="$(',
    'arc_install_or_reuse_exact "$finalizer_attempt_sidecar" "$final_manifest_sidecar"',
    'arc_install_or_reuse_exact "$finalizer_attempt" "$final_manifest"',
    'final_rollout_sha256="$(' , 'legacy_wal_policy="$(' ,
    '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/recovery_rollout.py run', '--execute',
    '--reward-evidence-output "$reward_evidence"',
)
if finalize[1].count(
    'arc_install_or_reuse_exact "$finalizer_attempt_sidecar" "$final_manifest_sidecar"'
) != 1 or finalize[1].count(
    'arc_install_or_reuse_exact "$finalizer_attempt" "$final_manifest"'
) != 1:
    raise SystemExit("finalizer attempt outputs are not each installed exactly once")
rollout_calls = [
    match.start()
    for match in re.finditer(
        re.escape('"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/recovery_rollout.py run'),
        finalize[1],
    )
]
if len(rollout_calls) != 2:
    raise SystemExit("final rollout block must contain exactly one plan and one execute call")
require_order(
    finalize[1],
    '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/build-production-manifest.py finalize',
    'final_rollout_sha256="$(',
    'arc_install_or_reuse_exact "$finalizer_attempt_sidecar" "$final_manifest_sidecar"',
    'arc_install_or_reuse_exact "$finalizer_attempt" "$final_manifest"',
    'legacy_wal_policy="$(',
    '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/recovery_rollout.py run',
    'ARC_RECOVERY_GO="GO $final_rollout_sha256',
)
if not rollout_calls[0] < finalize[1].find('ARC_RECOVERY_GO="GO $final_rollout_sha256') < rollout_calls[1]:
    raise SystemExit("final rollout execute authorization is not between plan and execute calls")
require(
    frontend[1], '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/recovery_rollout.py frontend-config',
    '--manifest "$final_manifest"', '--reward-evidence "$reward_evidence"',
    '--output "$frontend_config"', 'arc-network.recovered.json.sha256',
)
if frontend[1].count(
    '"$ARC_RECOVERY_PYTHON_PATH" -I scripts/recovery/recovery_rollout.py frontend-config'
) != 1:
    raise SystemExit("frontend config generator must execute exactly once")
PY
        python3 - "$ROLLOUT" "$rollout_file" <<'PY' || exit 1
import pathlib
import sys

blocks = []
current = []
inside = False
for line in pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines():
    if line == "```bash":
        if inside:
            raise SystemExit("nested bash fence in validator rollout")
        inside = True
        current = []
    elif line == "```" and inside:
        inside = False
        blocks.append("\n".join(current) + "\n")
    elif inside:
        current.append(line)
if inside or not blocks:
    raise SystemExit("unterminated or absent validator-rollout bash fences")
pathlib.Path(sys.argv[2]).write_text(
    "#!/usr/bin/env bash\n" + "\n".join(blocks), encoding="utf-8"
)
PY
        bash -n "$procedure_file" "$rollout_file" || exit 1
        shellcheck -S warning --exclude=SC2016,SC2034,SC2155 \
            "$procedure_file" "$rollout_file" || exit 1
    ) || return 1

    if grep -Fq -- 'config redacted' "$DRIVE_PREFREEZE_GATE"; then
        printf 'production Drive gate still reads the client identity from redacted output\n'
        return 1
    fi
    for literal in \
        '"$RCLONE_BIN" config show "$REMOTE_NAME"' \
        "grep -Eq '^[0-9a-f]{64} [0-9a-f]{64} [0-9a-f]{64}$'" \
        'POST_CLIENT_SHA="${POST_IDENTITY%% *}"' \
        'effective OAuth client changed during Drive prefreeze execution'
    do
        require_literal "$DRIVE_PREFREEZE_GATE" "$literal" \
            'Drive gate no longer binds one three-hash in-memory identity stream' || return 1
    done
    require_literal "$DRIVE_IDENTITY_HELPER" \
        'print(client_hash, account_hash, permission_hash)' \
        'Drive identity helper no longer emits exactly the three public hashes' || return 1
    for literal in \
        'Real rclone v1.75.0 redacts both OAuth client fields' \
        'FAKE_REDACTED_CLIENT=true' \
        'FAKE_REDACTED_CLIENT_SECRET=true' \
        'FAKE_CLIENT_SWITCH=true' \
        'config redacted capability-drive'
    do
        require_literal "$DRIVE_PREFREEZE_TEST" "$literal" \
            'Drive prefreeze regression test omits real redaction or client drift' || return 1
    done

    for file in "$RECOVERY_README" "$ROLLOUT"; do
        for literal in \
            'export PATH=/secure/operator/tools:/usr/bin:/bin' \
            '/etc/ssl/certs/ca-certificates.crt' \
            'ecd9dc38bc3efb7dbd6431f57e29d2f8d6a0f0d211e1464b3fef2cbfe266fcd2' \
            '74b4ce8f74b377f18ef1b3df7279c26cb3cd14c49e39ab1498575b209dc3f70f' \
            '/secure/operator/tools/openssl-3.0.13' \
            '724acbe911513d13f52bae0b8969b20336cd8618fc67898a6bf7847bf1a270ad' \
            '/secure/operator/tools/libssl.so.3' \
            '0c0f298a5b4b44526d20a07d126a55bf44b85eaab053b2b0118e5d806d28ea13' \
            '/secure/operator/tools/libcrypto.so.3' \
            'd6fc1bc9de29c55fc905f77edba1ccc7c7a50b32bd2bb9086b0d0b00104eafc4' \
            '/secure/operator/tools/ssh' \
            '47adf415134df7eff017e9557634696ba6b2a09f5a3bb1436d91d99b8a1cd5a6' \
            '/secure/operator/tools/scp' \
            '92608e03bd81bf6cd96697ce3379fdf6a4c9bdba6a699f16bcc80cf0f49ce144' \
            '/usr/bin/python3.12' \
            '1643dacd9feaedc58f3cc581e4d22577dfe25c09b10282936186ccf0f2e61118' \
            '.artifacts["linux-x86_64"].headless.id' \
            '/secure/operator/arc-v0.8-validator-restore/validator-public-keys.json'
        do
            require_literal "$file" "$literal" \
                'operator runbook omits an exact Ubuntu path, hash, or materialized input' \
                || return 1
        done
        if awk '
            /# BEGIN NATIVE MACOS / { native=1; next }
            /# END NATIVE MACOS / { native=0; next }
            !native { print }
        ' "$file" | grep -Eq '/private/etc/ssl/cert[.]pem|/opt/homebrew/'; then
            printf 'Ubuntu operator runbook retains a macOS proof/runtime path: %s\n' "$file"
            return 1
        fi
    done

    for literal in \
        '/secure/operator/tools/gh' \
        'c1be595a7357120e28886922c050fed34ad347c36adf37370ad91d4972a416d5' \
        'f3f9aff817f9766029e50adf9a7963c169e475b8f10c7927823568a0d9443db7' \
        '97c826f7e1a3940f6d18095ccdb0eaeebb5d66ec16fe60b9c5c47690e707485d' \
        '9a7b57700dc7acf0faeca152fc341f237704e81965b5a9656fe8ccee4931444a' \
        '73c7bd17ff0e6e52331a5adf7574e492f137ef52f9b288908413901f33c723b1' \
        '29a77804fd021a47d43afaf1c51c2a877c66ff56699e1d3173be6d57536b8e3b' \
        '700000000000' \
        '50000000000-byte (50 GB) safety margin' \
        '750000000000-byte (750 GB decimal)' \
        'https://developers.google.com/workspace/drive/api/guides/limits' \
        'I ATTEST 700000000000 BYTES REMAIN AND ARC IS THE ONLY DRIVE UPLOAD WRITER THIS QUOTA WINDOW' \
        'a23c8863860669003dc4660039fe642f5795c8c2195898ebc5d01afa1ac3d11c' \
        '3b0701113d8982d71c8cc74e5a1949f03c6f71da804cf4f3507315afbf07042c' \
        '27421348ac188f7381634ce1d521fe9fe774c75cab0d0d2086a052c9bac2da4b' \
        '74b4ce8f74b377f18ef1b3df7279c26cb3cd14c49e39ab1498575b209dc3f70f' \
        'systemctl mask --runtime --now' \
        '3.12.3-1ubuntu0.15' \
        '1:9.6p1-3ubuntu13.18' \
        '8.5.0-2ubuntu10.13' \
        '20260601~24.04.1' \
        '2.39.3-9ubuntu6.6' \
        'checkout --detach "$protected_main_sha"' \
        'status --porcelain=v1 --untracked-files=all' \
        '.github/workflows/validator-vault-rewrap.yml' \
        'bdb2dd477fe10e06e63123d6080f321fce4a251479a5af8a59ae2b47814ed7e9' \
        '7af66885356183b7c4ce4fc23f05c0c1f6a3f3a141c44db779b0678c848773d2' \
        '/secure/operator/pretag-materialized-v0.8.0/headless-linux-x86_64/arc-node-linux-x86_64' \
        '/secure/operator/pretag-materialized-v0.8.0/headless-linux-x86_64/genesis.toml' \
        'scripts/recovery/legacy-validator-set-40m.json.sha256' \
        'os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW' \
        '1615413b0cad59eedc8f9aa8ce41427e866f4b868f5b2148be48a1d722d7a3db' \
        '17238873' \
        "test \"\$(/usr/bin/tar -tzf \"\$caddy_archive\")\" = \"\$(printf 'LICENSE\\nREADME.md\\ncaddy')\"" \
        '/proc/self/fd/9 --config /proc/self/fd/8'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits a create-only input or Linux archive/download invariant' \
            || return 1
    done

    handoff_help="$(python3 "$CUTOVER_HANDOFF_HELPER" --help)" || return 1
    for literal in \
        --repository-root --full-handoff-dir --verifier-binary \
        --inspector-binary --genesis --main-commit --tag --repository --push-remote
    do
        printf '%s\n' "$handoff_help" | grep -Fq -- "$literal" || {
            printf 'cutover handoff helper omits documented option: %s\n' "$literal"
            return 1
        }
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits compact handoff helper option' || return 1
    done
    public_truth_help="$(python3 "$PUBLIC_TRUTH_HELPER" --help)" || return 1
    public_truth_section="$(awk '
        /^### Publish the sealed public truth through a second reviewed PR$/ { capture=1 }
        capture { print }
        capture && /^### Prove the exact second Pages run and public bytes$/ { exit }
    ' "$RECOVERY_README")"
    for option in \
        --readme --release-api --pages-workflow --pages-run --pages-jobs \
        --pages-api --pages-deployments --pages-statuses --frontend-config \
        --deployed-commit --deployed-sha256sums --published-workflow \
        --published-run --published-jobs --published-artifact-metadata \
        --published-artifact-zip --reward-evidence --rollout-manifest \
        --desktop-live-receipt --packaged-appimage-receipt \
        --macos-package-evidence-dir \
        --node --node-sha256 --output-dir
    do
        printf '%s\n' "$public_truth_help" | grep -Fq -- "$option" || {
            printf 'public-truth helper omits final required option: %s\n' "$option"
            return 1
        }
        grep -Fq -- "$option" <<< "$public_truth_section" || {
            printf 'recovery README omits final public-truth option: %s\n' "$option"
            return 1
        }
    done
    for obsolete in '--acceptance ' '--installer '
    do
        if grep -Fq -- "$obsolete" <<< "$public_truth_section"; then
            printf 'recovery README retains obsolete public-truth option: %s\n' "$obsolete"
            return 1
        fi
    done
    for literal in \
        'published acceptance evidence contract is not exactly 36 files' \
        'evidence/release/published-evidence.zip' \
        '--evidence-manifest "$published_acceptance_root/EVIDENCE-MANIFEST.json"' \
        '--evidence-root "$published_acceptance_root/evidence"' \
        'POST-RELEASE-ACCEPTANCE.json | /usr/bin/sort' \
        '.schema == "arc.post-release-acceptance.v2"' \
        'ARC_RECOVERY_NODE_PATH=/secure/operator/tools/node-v24.20.0' \
        '2f2c0da162318f0de47665410c7c8c2ed3d36c8f3105de4bbc61176c70a7cbf2' \
        '89af8424dd53e560b1933f87ba650d8bf57c83ca5a04600eefb31f416aabbae7' \
        '--node "$ARC_RECOVERY_NODE_PATH"' \
        '--node-sha256 "$ARC_RECOVERY_NODE_SHA256"' \
        '# BEGIN NATIVE MACOS DESKTOP LIVE PRODUCT GATE' \
        'ARC_LIVE_PORT=19090' \
        'DESKTOP-LIVE-INPUT.json' \
        'https://ferrumvir.github.io/arc-chain' \
        'arc-network.json?commit=$ARC_LIVE_FRONTEND_COMMIT' \
        'ARC_LIVE_CONFIG_SHA256=' \
        'ARC_LIVE_PLAYWRIGHT_REPORT=' \
        '/opt/homebrew/Cellar/lima/2.1.1/bin/limactl' \
        '83cbe5c60bcea3e4a500aeb577b5f104c2db489b0cba4a6e81cf4098bd2ee199' \
        'node-v24.20.0-darwin-arm64.tar.xz' \
        'b7bf7707070b950ba1ec5f1af3bb6de0f2b1962c5033973d94068ab021ef3014' \
        '9d050fd455b56426e25d4d603c7c501cbb2630348e836cf221dcce748e90588a' \
        '8e5f6f3429f8cdbe693cdc29904e9d5a7b127a494bd15c804bd54c7403bfcbe7' \
        '09dfcf187178ce1ab3ea6194c80d3ae082ad2a86dc1269ac963f94429e718122' \
        '"$ARC_LIVE_NODE_PATH" "$ARC_LIVE_NPM_CLI" ci --ignore-scripts' \
        'node_modules/@playwright/test/cli.js' \
        'playwright.live.config.ts' \
        'ARC_LIVE_VALIDATOR_HOST" = 140.82.16.112' \
        '/run/arc-v3-rpc-lax-${ARC_LIVE_ROLLOUT_MANIFEST_SHA256:0:16}/rpc.sock' \
        '97c826f7e1a3940f6d18095ccdb0eaeebb5d66ec16fe60b9c5c47690e707485d' \
        '9a7b57700dc7acf0faeca152fc341f237704e81965b5a9656fe8ccee4931444a' \
        '75ae4b414b57e0c52ad1cb24a9d7dae2496071fdf153c7fc8e94db3c9c4b0faa' \
        'StrictHostKeyChecking=yes' \
        'ExitOnForwardFailure=yes' \
        '-L "127.0.0.1:$ARC_LIVE_PORT:$ARC_LIVE_VALIDATOR_RPC_SOCKET"' \
        'diff-index --quiet HEAD --' \
        'update-index --really-refresh' \
        "substr(\$0,1,1) ~ /[a-zS]/" \
        'status --porcelain=v1 --untracked-files=all' \
        'ls-files --others --ignored --exclude-standard -- .' \
        'desktop/.env.local' \
        "':(exclude)desktop/node_modules/**'" \
        "':(exclude)desktop/dist/**'" \
        "':(exclude)desktop/test-results/**'" \
        'DESKTOP-LIVE-PRODUCT.json' \
        '# BEGIN LIMA DESKTOP LIVE RECEIPT IMPORT' \
        '--desktop-live-receipt "$desktop_live_receipt"' \
        '--packaged-appimage-receipt "$packaged_appimage_receipt"' \
        '--macos-package-evidence-dir "$macos_package_evidence"' \
        'scripts/release/packaged-appimage-live-gate.py' \
        'scripts/recovery/build-macos-package-provenance.py' \
        'ARC_LIVE_APPIMAGE_RECEIPT=' \
        'ARC_LIVE_APP_ARCHIVE=' \
        'ARC_LIVE_APP_ARCHIVE_SIGNATURE=' \
        'ARC_LIVE_DMG=' \
        'ARC_LIVE_MACOS_CONTROLLER_ATTEMPT=' \
        'ARC_LIVE_MACOS_PACKAGE_INSPECTION=' \
        'ARC_LIVE_MACOS_PACKAGE_PROVENANCE=' \
        'ARC_LIVE_MACOS_PACKAGE_PROVENANCE_VERIFICATION=' \
        'ARC_LIVE_MACOS_UPDATER_SIGNATURE_RECEIPT=' \
        'ARC_LIVE_NATIVE_ATTEMPT=' \
        'ARC_LIVE_NATIVE_HOME=' \
        'ARC_LIVE_NATIVE_INPUT=' \
        'ARC_LIVE_NATIVE_RECEIPT=' \
        'host-run' \
        'lima-verify' \
        'build-input' \
        'MACOS-PACKAGE-PROVENANCE-VERIFICATION.json' \
        '.productSurfaces.desktopLive.receipt == $desktop_live[0]' \
        '"scripts/release/verify-postcutover-product-surfaces.mjs"' \
        '.productSurfaces.nodeVersion == "v24.20.0"' \
        '.productSurfaces.readerSha256 == {' \
        '--slurpfile receipt "$acceptance_receipt"' \
        '.acceptance.receipt == $receipt[0]' \
        '/usr/bin/jq -cS '\''.acceptance.receipt'\'' "$public_truth_status"'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README is stale against the final public-truth evidence contract' \
            || return 1
    done
    if grep -Fq -- "':(exclude)desktop/.env" "$RECOVERY_README"; then
        printf 'recovery README allows an ignored Vite environment input into the live gate\n'
        return 1
    fi
    for literal in \
        'exact 36-file' \
        '`build-postrelease-public-truth.py`' \
        '`arc.post-release-acceptance.v2`' \
        '`arc.public-production-status.v1`' \
        'status embeds the full canonical v2 receipt'
    do
        require_literal "$PRODUCTION_RECOVERY_AUDIT" "$literal" \
            'production recovery audit is stale against the public-truth evidence boundary' \
            || return 1
    done
    for literal in \
        'arc-recovery-final.lock.json.sha256' \
        'legacy-maintenance-boundary.json' \
        'recovery.arcchkpt' \
        'refs/arc-recovery-handoffs/$protected_main_sha' \
        'scripts/release/create-cutover-handoff-commit.py' \
        'workflow run recovery-release-handoff.yml' \
        'arc-recovery-release-handoff-$protected_main_sha-$handoff_run_id-$handoff_run_attempt' \
        'handoff_run_id=' \
        'handoff_artifact_id="$(printf' \
        'handoff_artifact_digest="$(printf' \
        'unset GH_TOKEN' \
        'GH_TOKEN="$release_gh_token" "$ARC_RECOVERY_PYTHON_PATH" -I' \
        '--push-remote origin' \
        '.local_ref_state == "created" or .local_ref_state == "reused"' \
        '.remote_ref_state == "created" or .remote_ref_state == "reused"' \
        'collaborators?affiliation=direct&per_page=100' \
        'direct_collaborators_before=' \
        'repos/FerrumVir/arc-chain/collaborators/arisarcmarket' \
        '-f permission=pull' \
        'direct_collaborators_after=' \
        'PRETAG-COLLABORATOR-BASELINE.json' \
        '.[1].login == "arisarcmarket" and .[1].role_name == "write"' \
        'pretag_collaborator_reduced=' \
        'repos/FerrumVir/arc-chain/invitations?per_page=100' \
        'pending_writer_invitations' \
        'remote_release_count=' \
        '[.[] | select(.tag_name == "v0.8.0")] | length' \
        'repos/FerrumVir/arc-chain/immutable-releases --jq .enabled' \
        'repos/FerrumVir/arc-chain/rulesets/21690216' \
        'Restrict all ARC tag creation' \
        'repos/FerrumVir/arc-chain/rulesets/21667203' \
        'Protect all ARC tags from mutation' \
        'tag_ref_push_status=0' \
        '[.[] | select(.ref == "refs/tags/v0.8.0")] as $matches' \
        'GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null' \
        'GH_TOKEN="$release_gh_token" GH_PROMPT_DISABLED=1' \
        '-c core.hooksPath=/dev/null' \
        '-c credential.helper=' \
        'credential.https://github.com.helper=!$ARC_RECOVERY_GH_PATH auth git-credential' \
        '-c http.extraHeader=' \
        '-c http.https://github.com/.extraHeader=' \
        '-c protocol.allow=never' \
        '-c protocol.https.allow=always' \
        'push --porcelain --atomic --no-verify' \
        '--force-with-lease=refs/tags/v0.8.0:' \
        '$protected_main_sha:refs/tags/v0.8.0' \
        'remote_tag_after_state=' \
        'absence is proven and a fresh retry is safe' \
        'mandatory post-query proved the exact tag' \
        'tag_push_run_id=' \
        'actions/runs/$tag_push_run_id/attempts/$tag_push_run_attempt/jobs?per_page=100' \
        'Release requires workflow_dispatch with a positive cutover_handoff_artifact_id.' \
        'workflow run release.yml' \
        '-f tag=v0.8.0' \
        '-f cutover_handoff_artifact_id="$handoff_artifact_id"' \
        '-f cutover_handoff_artifact_digest="$handoff_artifact_digest"' \
        '-f cutover_handoff_run_attempt="$handoff_run_attempt"' \
        '-f pretag_run_id="$pretag_run_id"' \
        '-f pretag_run_attempt="$pretag_run_attempt"' \
        'scripts/release/wait-workflow-attempt.sh' \
        'a tag-push event' \
        'cannot carry the protected handoff artifact ID' \
        'Do not move, delete, recreate, or re-push the tag' \
        'never rerun the tag' \
        'or release workflow'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits compact handoff or manual release contract' \
            || return 1
    done
    for literal in \
        'HANDOFF-RUN-SELECTION.json' \
        'TAG-PUSH-RUN-SELECTION.json' \
        'RELEASE-RUN-SELECTION.json' \
        'Verify the immutable GitHub release without publication authority' \
        'expected_release_assets=' \
        '.immutable == true' \
        '| length) == 32' \
        'RELEASE-API-FINAL.json' \
        'frontend-push.XXXXXXXX' \
        '-c http.sslVerify=true' \
        'FRONTEND-MAIN-RULESET-BASELINE.json' \
        "frontend_branch='arc-recovery/frontend-v0.8.0'" \
        'repos/FerrumVir/arc-chain/git/matching-refs/heads/$frontend_branch' \
        '.parameters.required_approving_review_count = 0' \
        '.parameters.require_last_push_approval = false' \
        'trap frontend_restore_on_exit EXIT' \
        '-f commit_title="$frontend_pr_title" -f merge_method=squash' \
        '"$frontend_main_sha $protected_main_sha"' \
        'PAGES-RUN-SELECTION.json' \
        'Verify and assemble public console' \
        'Publish GitHub Pages' \
        'repos/FerrumVir/arc-chain/deployments' \
        './shared/frontend/arc-network.json' \
        'arc.post-release-installer-canary.v1' \
        'Already up to date at v0.8.23' \
        'scripts/recovery/recovery_rollout.py verify' \
        'POST-RELEASE-ACCEPTANCE.json' \
        'scripts/release/build-postrelease-public-truth.py' \
        "public_truth_branch='arc-recovery/public-truth-v0.8.23'" \
        'repos/FerrumVir/arc-chain/git/matching-refs/heads/$public_truth_branch' \
        'PUBLIC-TRUTH-RULESETS-BASELINE.json' \
        'PUBLIC-TRUTH-REVIEW-AUTHORIZATION.json' \
        'repository-owner-emergency' \
        'trap public_truth_restore_on_exit EXIT' \
        'PUBLIC-TRUTH-CHECKS-IMMEDIATELY-BEFORE-MERGE.json' \
        'PUBLIC-TRUTH-MERGE-TRANSPORT.json' \
        'PUBLIC-TRUTH-MERGE.json' \
        'public_truth_merge_receipt_sha256' \
        'PUBLIC-TRUTH-PAGES-RUN-SELECTION.json' \
        'actions/runs/$public_truth_pages_run_id/attempts/$public_truth_pages_run_attempt' \
        './shared/frontend/production-status.json' \
        'PUBLIC-TRUTH-ACCEPTANCE.json'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits an executable release or post-release receipt gate' \
            || return 1
    done
    if [ "$(grep -Fc 'git/matching-refs/heads/$frontend_branch' \
        "$RECOVERY_README")" -ne 2 ] \
        || [ "$(grep -Fc 'git/matching-refs/heads/$public_truth_branch' \
        "$RECOVERY_README")" -ne 2 ]; then
        printf 'branch probes do not use each exact branch variable twice\n'
        return 1
    fi
    if grep -Fq 'git/matching-refs/heads/arc-recovery/frontend/v0.8.0' \
        "$RECOVERY_README" \
        || grep -Fq 'git/matching-refs/heads/arc-recovery/public-truth/v0.8.0' \
        "$RECOVERY_README"; then
        printf 'branch probes retain a path that differs from the pushed branch\n'
        return 1
    fi
    for literal in \
        'required_approving_review_count = 0' \
        'require_last_push_approval = false' \
        '(.statusCheckRollup | length) == 33' \
        'all_required_checks_must_succeed:true' \
        'and .independent_review == false' \
        'Restore before parsing, accepting, or recording the merge response.' \
        'ruleset_restored_exactly:true'
    do
        grep -Fq -- "$literal" <<< "$public_truth_section" || {
            printf 'public-truth owner-emergency contract omits: %s\n' "$literal"
            return 1
        }
    done
    if [ "$(grep -Fc '.parameters.required_approving_review_count = 0' \
        <<< "$public_truth_section")" -ne 1 ] \
        || [ "$(grep -Fc '.parameters.require_last_push_approval = false' \
        <<< "$public_truth_section")" -ne 1 ]; then
        printf 'public-truth exception does not change exactly the two review fields once\n'
        return 1
    fi
    if grep -Eq '\.bypass_actors[[:space:]]*=[[:space:]]*\[|\.strict_required_status_checks_policy[[:space:]]*=[[:space:]]*false|\.parameters\.required_status_checks[[:space:]]*=[[:space:]]*\[\]' \
        <<< "$public_truth_section"; then
        printf 'public-truth owner-emergency path weakens checks or bypass policy\n'
        return 1
    fi
    for literal in \
        'first of two **native macOS shell** blocks' \
        'Lima root shell open and untouched' \
        '$ARC_MACOS_SECURE_HOME/.arc-recovery-transfer/v0.8.0-<protected-main-sha>' \
        '# BEGIN LIMA FINAL MACOS CANARY HANDOFF STAGE' \
        'arc.recovery.macos-final-canary-handoff.v1' \
        '# BEGIN NATIVE MACOS CANARY TRANSFER' \
        "ARC_MACOS_PROTECTED_CHECKOUT='<absolute protected-main checkout on the canary Mac>'" \
        "ARC_MACOS_OLD_CANARY_SHA='c5ca31acecd0a48dd49c9236040dda442abe29a8'" \
        'ARC_MACOS_FINAL_CANARY_ROOT="$ARC_MACOS_SECURE_HOME/.arc-pretag-community-canary-v0.8.0-$ARC_MACOS_PROTECTED_MAIN_SHA"' \
        'macos_canary_acceptance_source="$ARC_MACOS_FINAL_CANARY_ROOT/evidence/ACCEPTED.json"' \
        'ARC_CANARY_TRANSFER_PARENT="$ARC_MACOS_SECURE_HOME/.arc-recovery-transfer"' \
        '"$ARC_LIMACTL" copy --backend=scp' \
        '# BEGIN LIMA ROOT SHELL REVALIDATION AND MACOS RECEIPT IMPORT' \
        ': "${operator_checkout:?the original Lima root shell was lost}"' \
        'macos_canary_acceptance=/secure/operator/MACOS-CANARY-ACCEPTANCE.json' \
        'os.O_WRONLY | os.O_CREAT | os.O_EXCL | nofollow' \
        'arc_scoped_gh() {' \
        'PRETAG-COLLABORATOR-BASELINE.json' \
        '-f permission=push' \
        'required approving reviews only from collaborators with write access' \
        '# ON THE SELECTED VALIDATOR ROOT SHELL' \
        '# BACK IN THE LIMA OPERATOR ROOT SHELL' \
        "sealed_validator_origin='<exact sealed https:// origin printed by the plan>'"
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits a shell-boundary, scoped-authority, or restoration contract' \
            || return 1
    done
    if grep -Fq -- 'https://<sealed-validator-origin>' "$RECOVERY_README"; then
        printf 'diagnostic still prepends a scheme to an ambiguous origin placeholder\n'
        return 1
    fi
    collaborator_baseline_line="$(first_literal_line "$RECOVERY_README" \
        'PRETAG-COLLABORATOR-BASELINE.json')"
    collaborator_reduce_line="$(first_literal_line "$RECOVERY_README" \
        '-f permission=pull')"
    release_terminal_line="$(first_literal_line "$RECOVERY_README" \
        'release_api_live=')"
    collaborator_restore_line="$(first_literal_line "$RECOVERY_README" \
        '-f permission=push')"
    if [ -z "$collaborator_baseline_line" ] \
        || [ -z "$collaborator_reduce_line" ] \
        || [ -z "$release_terminal_line" ] \
        || [ -z "$collaborator_restore_line" ] \
        || [ "$collaborator_baseline_line" -ge "$collaborator_reduce_line" ] \
        || [ "$collaborator_reduce_line" -ge "$release_terminal_line" ] \
        || [ "$release_terminal_line" -ge "$collaborator_restore_line" ]; then
        printf 'reviewer baseline, reduction, immutable release proof, and exact restoration are misordered\n'
        return 1
    fi
    for forbidden in \
        "handoff_run_id='<" \
        "handoff_run_attempt='<" \
        "tag_push_run_id='<" \
        "release_run_id='<"
    do
        if grep -Fq -- "$forbidden" "$RECOVERY_README"; then
            printf 'recovery README retains unsafe manual run placeholder: %s\n' "$forbidden"
            return 1
        fi
    done
    if grep -Fq -- '.status == "built" and .build_type == "workflow"' \
        "$RECOVERY_README"; then
        printf 'recovery README treats nullable Pages status as a deployment proof\n'
        return 1
    fi
    for literal in \
        'scripts/release/create-cutover-handoff-commit.py --full-handoff-dir' \
        'Manually dispatch' \
        '`recovery-release-handoff.yml`' \
        '`cutover_handoff_artifact_id`' \
        '`cutover_handoff_artifact_digest`' \
        'exact direct set `FerrumVir` plus write-capable `arisarcmarket`' \
        'exact collaborator projection create-only' \
        'Reduce only `arisarcmarket` to' \
        '`pull` for the tag/release authority boundary' \
        'zero pending invitations' \
        '21690216' \
        '21667203' \
        'isolated authenticated Git push' \
        '`--force-with-lease=refs/tags/v0.8.0:`' \
        'proven absence is safe to retry' \
        'automatic `release.yml`' \
        'tag-push run is expected to fail' \
        'expected to fail in the initial validation job' \
        'Prove that exact error' \
        'move or recreate the tag'
    do
        require_literal "$ROLLOUT" "$literal" \
            'validator rollout omits compact handoff or manual release contract' \
            || return 1
    done
    for literal in \
        'API-select exactly one workflow/path/event/branch/SHA run' \
        'independent immutable-release verifier' \
        'unique 32-asset digest-bound contract' \
        'restore `arisarcmarket` to the exact sealed pre-tag `write` baseline' \
        'GitHub counts a required' \
        'approval only from a write-capable reviewer' \
        'temporarily' \
        'approval count and last-push approval' \
        'squash merge' \
        'successful `github-pages` deployment' \
        '`POST-RELEASE-ACCEPTANCE.json`' \
        'exact 36-file recursive evidence set' \
        '`evidence/release/published-evidence.zip`' \
        '`scripts/release/build-postrelease-public-truth.py`' \
        'exactly three create-only mode-0400' \
        '`arc.post-release-acceptance.v2`' \
        '`arc.public-production-status.v1`' \
        'status embeds the complete canonical v2 receipt' \
        'second single-parent PR' \
        'exact second `deploy-explorer.yml` run ID and run attempt' \
        '`PUBLIC-TRUTH-ACCEPTANCE.json`'
    do
        require_literal "$ROLLOUT" "$literal" \
            'validator rollout omits an executable release or post-release receipt gate' \
            || return 1
    done
    if grep -Fq -- 'immediately deletes that exact release ID without' \
        "$RECOVERY_README" "$ROLLOUT"; then
        printf 'operator docs still claim an attempted publication is deleted\n'
        return 1
    fi
    handoff_section="$(awk '
        /^## Create the compact release handoff and publish$/ { capture=1 }
        capture { print }
        capture && /^Keep the runtime package-mutation masks/ { exit }
    ' "$RECOVERY_README")"
    if printf '%s\n' "$handoff_section" | grep -Fq 'export GH_TOKEN'; then
        printf 'compact handoff runbook exports GitHub authority to repository code\n'
        return 1
    fi
    previous=0
    for literal in \
        'unset GH_TOKEN' \
        'release_gh_token="$(' \
        'handoff_receipt="$(' \
        'workflow run recovery-release-handoff.yml' \
        'handoff_artifact_id="$(printf' \
        'repos/FerrumVir/arc-chain/collaborators/arisarcmarket' \
        'pending_writer_invitations=' \
        'creation_ruleset=' \
        'mutation_ruleset=' \
        'tag_ref_push_status=0' \
        'tag_push_run_id=' \
        'workflow run release.yml'
    do
        line="$(printf '%s\n' "$handoff_section" | grep -nF -- "$literal" \
            | head -n 1 | cut -d: -f1)"
        if [ -z "$line" ] || [ "$line" -le "$previous" ]; then
            printf 'compact handoff/release command is absent or out of order: %s\n' \
                "$literal"
            return 1
        fi
        previous="$line"
    done

    post_release_acceptance_line="$(grep -nF -- 'POST-RELEASE-ACCEPTANCE.json' \
        "$RECOVERY_README" | tail -n 1 | cut -d: -f1)"
    public_truth_acceptance_line="$(grep -nF -- 'PUBLIC-TRUTH-ACCEPTANCE.json' \
        "$RECOVERY_README" | tail -n 1 | cut -d: -f1)"
    post_release_unmask_line="$(grep -nF -- '/usr/bin/systemctl unmask --runtime' \
        "$RECOVERY_README" | tail -n 1 | cut -d: -f1)"
    procedure_end_line="$(grep -nF -- \
        '<!-- END EXECUTABLE PRODUCTION RECOVERY PROCEDURE -->' \
        "$RECOVERY_README" | cut -d: -f1)"
    if [ -z "$post_release_acceptance_line" ] \
        || [ -z "$public_truth_acceptance_line" ] \
        || [ -z "$post_release_unmask_line" ] \
        || [ -z "$procedure_end_line" ] \
        || [ "$post_release_acceptance_line" -ge "$public_truth_acceptance_line" ] \
        || [ "$public_truth_acceptance_line" -ge "$post_release_unmask_line" ] \
        || [ "$post_release_unmask_line" -ge "$procedure_end_line" ]; then
        printf 'executable procedure misorders post-release, public-truth, and unmask gates\n'
        return 1
    fi

    if grep -Eq '751619276800|750 GiB|700 GiB' \
        "$RECOVERY_README" "$DRIVE_PREFREEZE_GATE"; then
        printf 'Drive recovery policy retains a binary-unit quota above the decimal cap\n'
        return 1
    fi

    for literal in \
        '700000000000 bytes (700 GB decimal)' \
        '50000000000 bytes (50 GB)' \
        'https://developers.google.com/workspace/drive/api/guides/limits'
    do
        require_literal "$ROLLOUT" "$literal" \
            'validator rollout omits the reviewed decimal Drive quota boundary' \
            || return 1
    done

    for pair in \
        '["headless","linux-x86_64"]' \
        '["headless","linux-arm64"]' \
        '["headless","macos-arm64"]' \
        '["headless","macos-x86_64"]' \
        '["headless","windows-x86_64"]' \
        '["desktop","linux-x86_64"]' \
        '["desktop","macos-arm64"]' \
        '["desktop","macos-x86_64"]' \
        '["desktop","windows-x86_64"]'
    do
        count="$(grep -Fc -- "$pair" "$RECOVERY_README")"
        if [ "$count" -lt 2 ]; then
            printf 'pre-tag selection/input-set commands do not carry both shapes for %s\n' "$pair"
            return 1
        fi
    done
    require_literal "$RECOVERY_README" 'artifact_id: $s.artifacts[$platform][$kind].id' \
        'pre-tag input set does not bind the selected artifact ID' || return 1
    require_literal "$RECOVERY_README" 'raw_actions_zip:' \
        'pre-tag input set does not bind the raw Actions response' || return 1

    previous=0
    for literal in \
        'scripts/release/materialize-pretag-artifacts.py' \
        'scripts/release/restore-validator-vault.py restore' \
        'scripts/recovery/archive-fleet-to-drive.sh prepare-writers' \
        'scripts/recovery/archive-fleet-to-drive.sh seal-freeze-plan' \
        $'scripts/recovery/archive-fleet-to-drive.sh capture \\' \
        'scripts/release/restore-validator-vault.py install' \
        'scripts/recovery/build-production-manifest.py select-source' \
        $'"$arc_node_linux" recovery export \\' \
        $'offline_signer "$signing_binary" recovery sign \\' \
        $'scripts/recovery/build-production-manifest.py prearchive \\' \
        $'scripts/recovery/archive-fleet-to-drive.sh seal \\'
    do
        line="$(first_literal_line "$RECOVERY_README" "$literal")"
        if [ -z "$line" ] || [ "$line" -le "$previous" ]; then
            printf 'recovery command is absent or out of mandatory order: %s\n' "$literal"
            return 1
        fi
        previous="$line"
    done

    previous="$(first_literal_line "$ROLLOUT" 'Only after this successful capture')"
    line="$(first_literal_line "$ROLLOUT" $'"$ARC_RECOVERY_PYTHON_PATH" -I scripts/release/restore-validator-vault.py install \\')"
    if [ -z "$previous" ] || [ -z "$line" ] || [ "$line" -le "$previous" ]; then
        printf 'validator rollout places vault install before the successful capture boundary\n'
        return 1
    fi

    count="$(grep -Fc -- '--validator-public-keys /secure/operator/production-input-stage-v0.8.0/validator-public-keys.json' "$RECOVERY_README")"
    assert_equals 2 "$count" \
        'archive plan and execute do not both use the staged validator manifest' || return 1

    for literal in \
        'signing_keys=(' \
        'test "${#signing_keys[@]}" = 5' \
        'NYC.validator-key.json' 'LAX.validator-key.json' 'AMS.validator-key.json' \
        'LHR.validator-key.json' 'NRT.validator-key.json' \
        'protected build-metadata hash' \
        $'(cd /secure/operator && \\' \
        '/usr/bin/sha256sum --check --strict arc-network.recovered.json.sha256)'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits the isolated five-key or frontend-sidecar contract' \
            || return 1
    done

    audit_block="$(awk '
        /A later read-only audit can use externally captured evidence:/ { capture=1; lines=0 }
        capture { print; lines += 1; if (lines == 8) exit }
    ' "$RECOVERY_README")"
    printf '%s\n' "$audit_block" \
        | grep -Fq -- '--manifest /secure/operator/arc-recovery-final.lock.json' || {
        printf 'final reward audit still targets the pre-final recovery manifest\n'
        return 1
    }

    if grep -Eq -- \
        '/secure/operator/pretag-linux-x86_64/arc-node|--genesis /secure/operator/genesis[.]toml|--validator-public-keys /secure/operator/validator-public-keys[.]json|five physically separate signing stations|never gather five private keys|shasum -a 256 -c /secure/operator/arc-network[.]recovered[.]json[.]sha256' \
        "$RECOVERY_README"; then
        printf 'recovery README retains a stale materialization, signing, or sidecar command\n'
        return 1
    fi
}

recovery_plan_read_only_scope_is_truthful() {
    local literal
    for literal in \
        'makes no persistent recovery-managed change' \
        'Production probes stream directly over the pinned' \
        'do not install a remote rollout helper before the exact GO' \
        'private mode-`0600` rclone-config copy and an isolated disposable `HOME`.' \
        'OAuth refresh and cache writes remain inside that root' \
        'original operator config is re-proved afterward.' \
        'Normal SSH and service audit logs may record that read access.'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits the scoped non-mutating plan contract' \
            || return 1
    done
    for literal in \
        'defaults to recovery-state read-only' \
        'streams production probes over pinned SSH without installing a remote rollout' \
        'Root-pinned archive metadata fetches use an exact private mode-`0600`' \
        'writes are removed with that root on success or failure' \
        'operator config is re-proved afterward.' \
        'before any persistent' \
        'Normal SSH and service audit logs may record plan access.'
    do
        require_literal "$PRODUCTION_RECOVERY_AUDIT" "$literal" \
            'production recovery audit omits the scoped non-mutating plan contract' \
            || return 1
    done
    if grep -Fq -- \
        'It changes no local/remote directory, process, service,' \
        "$RECOVERY_README"; then
        printf 'recovery README retains the impossible absolute no-host-change claim\n'
        return 1
    fi

    for literal in \
        'dedicated, invocation-scoped process group' \
        'disposable mode-0600 rclone config copy' \
        'source SSH identity and rclone config' \
        'remain byte-for-byte unchanged' \
        'normal success, plan return, or fail-closed error' \
        'Nested `prepare-writers` -> `audit-writers` execution' \
        'mode-0700 dispatcher gate beneath the caller' \
        'physically contained by the gate' \
        'forwards a parent-targeted `SIGHUP`, `SIGINT`, or' \
        '`SIGTERM` exactly once to the entire phase group' \
        'removes and verifies absence of the whole gate' \
        'returning 129, 130, or' \
        'signal-ignoring descendant tries to recreate' \
        'bounded opportunity to finish its EXIT' \
        'guardian leads its own process group' \
        'sweeps the gate on that receipt alone' \
        'sentinel must never query phase-group membership itself' \
        'own `ps` child is counted as a member' \
        'An unsignaled internal cleanup failure returns 125' \
        'preserves its required 129, 130, or' \
        'guardian takes over if the dispatcher is lost to `SIGKILL`' \
        'Direct `SIGKILL` of both the' \
        'phase and its guardian, or loss of the operator'
    do
        require_literal "$RECOVERY_README" "$literal" \
            'recovery README omits the invocation-scoped credential cleanup contract' \
            || return 1
    done
    for literal in \
        '`preflight` makes no Drive object mutation' \
        'may refresh OAuth state only in the caller-selected RCLONE_CONFIG' \
        'orchestrator supplies a disposable mode-0600 copy' \
        'standalone caller must provide the same isolation'
    do
        require_literal "$DRIVE_PREFREEZE_GATE" "$literal" \
            'Drive prefreeze help obscures its local OAuth refresh boundary' \
            || return 1
    done
    for literal in \
        'PLAN ONLY; no persistent host file, unit, cgroup, or local audit was changed' \
        'PLAN ONLY; no persistent service or recovery-managed remote/local file was changed' \
        'PLAN ONLY; no persistent remote, Drive, or source credential/config file was changed'
    do
        require_literal "$ARCHIVE_TOOL" "$literal" \
            'archive plan output omits its persistent-state scope' \
            || return 1
    done
}

owner_emergency_recovery_receipt_replaces_ceremonial_approval() {
    local required verify_line sync_line wrapper_call_line signing_line
    for required in \
        'The six validator identities are not six independent human operators.' \
        '`owner_emergency_recovery`' \
        '`owner-emergency-recovery-approval.yml`' \
        '`arc.recovery.owner-emergency-recovery.v3`' \
        'locally is not authorization.' \
        'root-owned mode-0700 attempt directory' \
        'input file becomes root-owned mode 0400.' \
        '`H/T=H+1/hash/state/final-round/C/F/boundary/checkpoint`' \
        'epoch/set 1/1' \
        'does not claim six-human' \
        'owner_recovery_gh_token="$(' \
        'arc_scoped_gh "$owner_recovery_gh_token" workflow run' \
        '-f expected_main_sha="$protected_main_sha"' \
        '-f checkpoint_manifest_hash="$checkpoint_manifest_hash"' \
        '-f source_height="$reference_block_height"' \
        '-f transition_height="$transition_height"' \
        '-f source_block_hash="$source_block_hash"' \
        '-f source_state_root="$source_state_root"' \
        '-f source_consensus_round="$reference_source_consensus_round"' \
        '-f observed_cutoff_height="$observed_cutoff_height"' \
        '-f reopening_floor_height="$reopening_floor_height"' \
        '-f legacy_maintenance_boundary_sha256="$legacy_maintenance_boundary_sha256"' \
        '-f validator_public_keys_sha256="$validator_public_keys_sha256"' \
        '-f nyc_public_key="$owner_recovery_nyc_public_key"' \
        '-f sgp_public_key="$owner_recovery_sgp_public_key"' \
        '-f confirmation="AUTHORIZE ARC OWNER EMERGENCY RECOVERY $protected_main_sha H=$reference_block_height T=$transition_height HASH=$source_block_hash STATE=$source_state_root ROUND=$reference_source_consensus_round C=$observed_cutoff_height F=$reopening_floor_height BOUNDARY=$legacy_maintenance_boundary_sha256 CHECKPOINT=$checkpoint_manifest_hash"' \
        'GH_TOKEN="$owner_recovery_gh_token" scripts/release/wait-workflow-attempt.sh' \
        'actions/runs/$owner_recovery_run_id/attempts/$owner_recovery_run_attempt/jobs?per_page=100' \
        'arc-owner-emergency-recovery-$protected_main_sha-$owner_recovery_run_id-attempt-$owner_recovery_run_attempt' \
        'actions/artifacts/$owner_recovery_artifact_id/zip' \
        "root:root:400:1" \
        'unset owner_recovery_gh_token' \
        '"$owner_recovery_helper" verify-github-artifact' \
        '--workflow-json "$owner_recovery_workflow_json"' \
        '--run-json "$owner_recovery_run_json"' \
        '--jobs-json "$owner_recovery_jobs_json"' \
        '--artifact-json "$owner_recovery_artifact_json"' \
        '--artifact-zip "$owner_recovery_artifact_zip"' \
        '--run-id "$owner_recovery_run_id"' \
        '--run-attempt "$owner_recovery_run_attempt"' \
        '--artifact-id "$owner_recovery_artifact_id"' \
        '--artifact-digest "$owner_recovery_artifact_digest"' \
        '--source-main-sha "$protected_main_sha"' \
        '--checkpoint-manifest-hash "$checkpoint_manifest_hash"' \
        '--source-height "$reference_block_height"' \
        '--transition-height "$transition_height"' \
        '--source-block-hash "$source_block_hash"' \
        '--source-state-root "$source_state_root"' \
        '--source-consensus-round "$reference_source_consensus_round"' \
        '--observed-cutoff-height "$observed_cutoff_height"' \
        '--reopening-floor-height "$reopening_floor_height"' \
        '--legacy-maintenance-boundary-sha256 "$legacy_maintenance_boundary_sha256"' \
        '--validator-public-keys "$validator_public_keys"' \
        '--validator-public-keys-sha256 "$validator_public_keys_sha256"' \
        '--output "$owner_recovery_receipt"' \
        '--max-age-seconds 900' \
        'verify_owner_recovery_authorization() {' \
        '/usr/bin/sync -f "$owner_recovery_output"' \
        '/usr/bin/sync -f "$owner_recovery_attempt_root"'
    do
        require_literal "$RECOVERY_README" "$required" \
            'recovery signing guide omits the durable owner emergency receipt contract' \
            || return 1
    done
    for required in \
        'Checkpoint signing has a separate, durable authorization boundary.' \
        '`owner-emergency-recovery-approval.yml`' \
        '`owner-emergency-recovery.py verify-github-artifact`' \
        '`arc.recovery.owner-emergency-recovery.v3`' \
        'actor and triggering actor are both the pinned owner' \
        'exact-attempt jobs' \
        'text is not authorization.' \
        'GitHub-authenticated `owner_emergency_recovery` decision' \
        'capture-derived `H`, `T=H+1`' \
        'does not claim six-human approval'
    do
        require_literal "$PRODUCTION_RECOVERY_AUDIT" "$required" \
            'production recovery audit omits the owner emergency receipt boundary' \
            || return 1
    done
    verify_line="$(first_literal_line "$RECOVERY_README" \
        '"$owner_recovery_helper" verify-github-artifact')"
    sync_line="$(first_literal_line "$RECOVERY_README" \
        '/usr/bin/sync -f "$owner_recovery_attempt_root"')"
    wrapper_call_line="$(grep -nFx -- 'verify_owner_recovery_authorization' \
        "$RECOVERY_README" | cut -d: -f1)"
    signing_line="$(first_literal_line "$RECOVERY_README" 'for index in "${!signing_keys[@]}"; do')"
    if [ -z "$verify_line" ] || [ -z "$sync_line" ] \
        || [ -z "$wrapper_call_line" ] || [ -z "$signing_line" ] \
        || [ "$verify_line" -ge "$sync_line" ] \
        || [ "$sync_line" -ge "$wrapper_call_line" ] \
        || [ $((wrapper_call_line + 1)) -ne "$signing_line" ]; then
        printf 'GitHub owner verification wrapper is not immediately before the signing loop\n'
        return 1
    fi
    if grep -Eq -- \
        'checkpoint_approval_phrase=|After all six operators compare it out of band|IFS= read -r checkpoint_approval|"\$owner_recovery_helper" (draft|seal|verify) ' \
        "$RECOVERY_README"; then
        printf 'local or ceremonial checkpoint approval remains in the recovery guide\n'
        return 1
    fi
    python3 - "$RECOVERY_README" "$OWNER_EMERGENCY_WORKFLOW" <<'PY' || return 1
import pathlib
import re
import sys

readme = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")
workflow = pathlib.Path(sys.argv[2]).read_text(encoding="utf-8")
expected_inputs = [
    "expected_main_sha", "checkpoint_manifest_hash", "source_height",
    "transition_height", "source_block_hash", "source_state_root",
    "source_consensus_round", "observed_cutoff_height", "reopening_floor_height",
    "legacy_maintenance_boundary_sha256", "validator_public_keys_sha256",
    "nyc_public_key", "lax_public_key", "ams_public_key", "lhr_public_key",
    "nrt_public_key", "sgp_public_key", "confirmation",
]
inputs_body = workflow.split("    inputs:\n", 1)[1].split("\npermissions:\n", 1)[0]
workflow_inputs = re.findall(r"(?m)^      ([a-z0-9_]+):$", inputs_body)
assert workflow_inputs == expected_inputs, workflow_inputs
expected_title = (
    "run-name: Owner recovery approval for ${{ inputs.expected_main_sha }} "
    "H=${{ inputs.source_height }} at ${{ inputs.checkpoint_manifest_hash }}"
)
assert workflow.count(expected_title) == 1

dispatch = readme.split(
    'arc_scoped_gh "$owner_recovery_gh_token" workflow run', 1
)[1].split("owner_recovery_new_runs='[]'", 1)[0]
dispatch_inputs = re.findall(r"(?m)^  -f ([a-z0-9_]+)=", dispatch)
assert dispatch_inputs == expected_inputs, dispatch_inputs
confirmation = (
    '-f confirmation="AUTHORIZE ARC OWNER EMERGENCY RECOVERY '
    '$protected_main_sha H=$reference_block_height T=$transition_height '
    'HASH=$source_block_hash STATE=$source_state_root '
    'ROUND=$reference_source_consensus_round C=$observed_cutoff_height '
    'F=$reopening_floor_height BOUNDARY=$legacy_maintenance_boundary_sha256 '
    'CHECKPOINT=$checkpoint_manifest_hash"'
)
assert dispatch.count(confirmation) == 1

verification = readme.split(
    '"$owner_recovery_helper" verify-github-artifact', 1
)[1].split('for owner_recovery_output in', 1)[0]
expected_verify_args = [
    "workflow-json", "run-json", "jobs-json", "artifact-json", "artifact-zip",
    "run-id", "run-attempt", "artifact-id", "artifact-digest", "source-main-sha",
    "checkpoint-manifest-hash", "source-height", "transition-height",
    "source-block-hash", "source-state-root", "source-consensus-round",
    "observed-cutoff-height", "reopening-floor-height",
    "legacy-maintenance-boundary-sha256", "validator-public-keys",
    "validator-public-keys-sha256", "output", "max-age-seconds",
]
assert re.findall(r"(?m)^    --([a-z0-9-]+)(?: |$)", verification) == expected_verify_args

signing = readme.split("signing_keys=(", 1)[1].split("\n)", 1)[0]
assert re.findall(r"keys/([A-Z]+)\.validator-key\.json", signing) == [
    "NYC", "LAX", "AMS", "LHR", "NRT"
]
PY
    test -f "$OWNER_EMERGENCY_HELPER" && test -f "$OWNER_EMERGENCY_SCHEMA" || {
        printf 'documented owner emergency helper or schema is missing\n'
        return 1
    }
}

public_test_network_copy_excludes_legacy_financial_claims() {
    local retired
    for retired in contracts/ARCStaking.sol contracts/ArcBridge.sol contracts/TaxSplitter.sol EVOLUTION-LOG.md; do
        if [ -e "$REPO_ROOT/$retired" ]; then
            printf 'Remove retired legacy artifact: %s\n' "$retired"
            return 1
        fi
    done
    if grep -Eiq '## ARC Token|0x672fdba|ERC-20 holders migrate' "$README" \
        || grep -Eiq 'APY|\| (Lite|Spark|Arc|Core) \|' "$REPO_ROOT/ARCHITECTURE.md" \
        || grep -Eiq '0x672fdba|mainnet' "$REPO_ROOT/desktop/src/screens/Wallet.tsx" \
        || grep -Fq 'EVOLUTION-LOG.md' "$REPO_ROOT/AGENTS.md"; then
        printf 'Remove legacy token, mainnet migration, and APY claims from public test network surfaces\n'
        return 1
    fi
    require_literal "$README" 'have no monetary value' 'README must disclose testnet units have no monetary value' \
        && require_literal "$REPO_ROOT/ARCHITECTURE.md" 'have no monetary value' 'Architecture must disclose testnet units have no monetary value' \
        && require_literal "$REPO_ROOT/desktop/src/screens/Wallet.tsx" 'no monetary value' 'Wallet must disclose testnet units have no monetary value' \
        && require_literal "$REPO_ROOT/dashboard/index.html" 'A public test network view' 'Dashboard must identify the public test network'
}

run_test 'public test network surfaces exclude legacy financial claims and retired artifacts' public_test_network_copy_excludes_legacy_financial_claims
run_test 'published v0.7.15 and unpublished candidate v0.7.16 legacy bridge status and pins agree across guides, fixtures, and workflow' published_legacy_bridge_status_is_consistent
run_test 'workspace, desktop, legacy bridge crate, and changelog agree on published v0.8.32 and unpublished candidate v0.7.16 while preserving dated historical snapshots' candidate_version_is_consistent
run_test 'install commands pin exact published v0.8.32 under existing-recovered-chain-update-v1 and preserve historical snapshots and legacy refusal' candidate_install_commands_are_exact_and_honest
run_test 'active docs and current changelog entry preserve exact v0.8.32 publication, validator finalization, legacy-bridge, historical, and worker boundaries' release_status_and_deployment_boundaries_are_truthful
run_test 'release-status guards reject stale v0.8.26/v0.8.29/v0.8.30/v0.8.31 claims, v0.7.15/v0.7.16 conflation, and uptake/coverage/operator overclaims while preserving dated history' release_status_guards_reject_stale_and_conflated_claims
run_test 'headless worker-mode policy, same-version reconciliation, walkthrough full mode, and desktop update profile stay truthful' headless_worker_mode_and_desktop_profile_are_truthful
run_test 'README and headless guide share the same unpinned update-only commands' manual_updater_commands_are_identical
run_test 'headless platform claims match the canonical release asset contract' headless_platform_claims_match_release_assets
run_test 'desktop docs and generated release notes match artifacts, updater, and reward evidence' desktop_and_release_notes_match_the_artifact_and_reward_contract
run_test 'production origins and receipt-backed status copy are exact' production_origins_and_evidence_are_exact
run_test 'activation copy fails closed and archived guides carry recovery warnings' activation_and_archived_guides_fail_closed_in_copy
run_test 'operator docs require fresh v3 state, loopback RPC, and full transaction rollback' persistence_rpc_and_transaction_copy_match_the_installer
run_test 'README counts and desktop secret/payment copy match the current tree' readme_counts_and_desktop_secret_copy_match_the_tree
run_test 'community support, permissions, and block-history answers stay actionable' community_support_and_history_copy_is_actionable
run_test 'hardware evidence boundaries accept ordinary prose wrapping' hardware_evidence_boundary_accepts_wrapped_prose
run_test 'hardware evidence boundaries reject unsupported minimum-RAM claims' hardware_evidence_boundary_rejects_unsupported_claims
run_test 'candidate facts remain source-bound and dated without unsupported floors' factual_candidate_copy_matches_source_and_release_gates
run_test 'hardened canary and vault runbooks match their current command parsers' hardened_canary_and_vault_commands_match_current_parsers
run_test 'recovery archive commands pin tools, external intent, and exact rollout journals' recovery_archive_commands_are_exact_and_resumable
run_test 'operator recovery commands are Ubuntu-pinned, create-only, and ordered' operator_recovery_commands_are_linux_pinned_and_ordered
run_test 'recovery plan documents a scoped persistent-state read-only boundary' recovery_plan_read_only_scope_is_truthful
run_test 'checkpoint signing uses a durable owner emergency authorization receipt' owner_emergency_recovery_receipt_replaces_ceremonial_approval

finish_tests
