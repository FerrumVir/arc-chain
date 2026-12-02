#!/usr/bin/env bash

if [ "${BASH_SOURCE[0]:-}" = "$0" ]; then
    printf 'headless-v0715-upgrade-scenario.sh must be sourced from headless-v07-acceptance.sh\n' >&2
    exit 1
fi

log_line_count() {
    local file="$1"
    if [ -f "$file" ]; then
        awk 'END { print NR }' "$file"
    else
        printf '0\n'
    fi
}

stop_arc_node_cleanly() {
    local context="$1"
    if ! sudo systemctl stop arc-node.service; then
        fail "$context: sudo systemctl stop arc-node.service failed; fix unit shutdown before snapshotting or advancing"
    fi
    local show_output
    if ! show_output="$(
        systemctl show \
            -p ActiveState \
            -p SubState \
            -p MainPID \
            -p Result \
            -p ExecMainCode \
            -p ExecMainStatus \
            arc-node.service
    )"; then
        fail "$context: systemctl show arc-node.service failed; inspect unit state before snapshotting or advancing"
    fi
    if [ -z "$show_output" ]; then
        fail "$context: systemctl show arc-node.service returned no properties; inspect unit state before snapshotting or advancing"
    fi
    local active_state="" sub_state="" unit_main_pid="" unit_result="" exec_main_code="" exec_main_status=""
    local seen_active=0 seen_sub=0 seen_pid=0 seen_result=0 seen_code=0 seen_status=0
    local line key value
    while IFS= read -r line; do
        case "$line" in
            *=*)
                key="${line%%=*}"
                value="${line#*=}"
                ;;
            *)
                fail "$context: malformed systemctl show line ($line); inspect arc-node.service shutdown status before snapshotting or advancing"
                ;;
        esac
        if [ -z "$key" ] || [ -z "$value" ]; then
            fail "$context: empty key or value in systemctl show line ($line); inspect arc-node.service shutdown status before snapshotting or advancing"
        fi
        case "$key" in
            ActiveState)
                [ "$seen_active" -eq 0 ] || fail "$context: duplicate ActiveState property in systemctl show output"
                seen_active=1
                active_state="$value"
                ;;
            SubState)
                [ "$seen_sub" -eq 0 ] || fail "$context: duplicate SubState property in systemctl show output"
                seen_sub=1
                sub_state="$value"
                ;;
            MainPID)
                [ "$seen_pid" -eq 0 ] || fail "$context: duplicate MainPID property in systemctl show output"
                seen_pid=1
                unit_main_pid="$value"
                ;;
            Result)
                [ "$seen_result" -eq 0 ] || fail "$context: duplicate Result property in systemctl show output"
                seen_result=1
                unit_result="$value"
                ;;
            ExecMainCode)
                [ "$seen_code" -eq 0 ] || fail "$context: duplicate ExecMainCode property in systemctl show output"
                seen_code=1
                exec_main_code="$value"
                ;;
            ExecMainStatus)
                [ "$seen_status" -eq 0 ] || fail "$context: duplicate ExecMainStatus property in systemctl show output"
                seen_status=1
                exec_main_status="$value"
                ;;
            *)
                fail "$context: unexpected systemctl show property $key=$value; inspect arc-node.service shutdown status before snapshotting or advancing"
                ;;
        esac
    done <<< "$show_output"
    local missing=""
    [ "$seen_active" -eq 1 ] || missing="${missing:+$missing, }ActiveState"
    [ "$seen_sub" -eq 1 ] || missing="${missing:+$missing, }SubState"
    [ "$seen_pid" -eq 1 ] || missing="${missing:+$missing, }MainPID"
    [ "$seen_result" -eq 1 ] || missing="${missing:+$missing, }Result"
    [ "$seen_code" -eq 1 ] || missing="${missing:+$missing, }ExecMainCode"
    [ "$seen_status" -eq 1 ] || missing="${missing:+$missing, }ExecMainStatus"
    if [ -n "$missing" ]; then
        fail "$context: systemctl show arc-node.service omitted required shutdown properties ($missing); inspect unit state before snapshotting or advancing"
    fi
    if [ "$active_state" != inactive ] \
        || [ "$sub_state" != dead ] \
        || [ "$unit_main_pid" != 0 ] \
        || [ "$unit_result" != success ] \
        || [ "$exec_main_code" != 1 ] \
        || [ "$exec_main_status" != 0 ]; then
        fail "$context: arc-node.service did not stop cleanly (ActiveState=$active_state SubState=$sub_state MainPID=$unit_main_pid Result=$unit_result ExecMainCode=$exec_main_code ExecMainStatus=$exec_main_status; expected ActiveState=inactive SubState=dead MainPID=0 Result=success ExecMainCode=1 ExecMainStatus=0); fix unclean shutdown before snapshotting or advancing"
    fi
}

assert_no_running_node_release() {
    local arc_root="${1:-}" retired_tag="${2:-}" binary_asset="${3:-}" context="${4:-}"
    [ -n "$context" ] || fail "assert_no_running_node_release requires a non-empty context"
    [ -n "$arc_root" ] || fail "$context: assert_no_running_node_release requires a non-empty arc_root"
    [ -n "$retired_tag" ] || fail "$context: assert_no_running_node_release requires a non-empty retired_tag"
    [ -n "$binary_asset" ] || fail "$context: assert_no_running_node_release requires a non-empty binary_asset"
    local proc_root="${ARC_PROC_ROOT:-/proc}"
    [ -d "$proc_root" ] || fail "$context: proc root $proc_root is not an accessible directory"
    while [ "$proc_root" != / ] && [ "${proc_root%/}" != "$proc_root" ]; do
        proc_root="${proc_root%/}"
    done
    if [ "$proc_root" = /proc ]; then
        local self_exe=""
        self_exe="$(readlink "/proc/$$/exe" 2>/dev/null || true)"
        if [ ! -L "/proc/$$/exe" ] || [ -z "$self_exe" ]; then
            fail "$context: /proc/$$/exe is unreadable; cannot verify retired release processes are absent"
        fi
    fi
    [ -d "$arc_root" ] || fail "$context: arc_root $arc_root is not an existing directory; fix the install path before checking retired processes"
    local normalized_arc_root
    if ! normalized_arc_root="$(cd -P -- "$arc_root" && pwd -P)"; then
        fail "$context: failed to resolve arc_root directory $arc_root"
    fi
    [ "$normalized_arc_root" != / ] || fail "$context: assert_no_running_node_release arc_root must not be /"
    local retired_exe="$normalized_arc_root/legacy-bridge/releases/$retired_tag/$binary_asset"
    local bridge_exe="$normalized_arc_root/bin/arc-node"
    local prev_bridge_exe="$normalized_arc_root/bin/arc-node.prev"
    local inspected_count=0
    local proc_dir proc_pid exe
    for proc_dir in "$proc_root"/[0-9]*; do
        [ -d "$proc_dir" ] || continue
        proc_pid="${proc_dir##*/}"
        case "$proc_pid" in
            *[!0-9]* | "") continue ;;
        esac
        exe="$(readlink "$proc_dir/exe" 2>/dev/null || true)"
        [ -n "$exe" ] || continue
        inspected_count=$((inspected_count + 1))
        case "$exe" in
            "$retired_exe" | "$retired_exe (deleted)")
                fail "$context: retired release $retired_tag still running as pid $proc_pid ($exe)"
                ;;
            "$bridge_exe" | "$bridge_exe (deleted)" | "$prev_bridge_exe" | "$prev_bridge_exe (deleted)")
                fail "$context: leaked bridge launcher or helper still running as pid $proc_pid ($exe)"
                ;;
        esac
    done
    if [ "$inspected_count" -eq 0 ]; then
        fail "$context: inspected zero readable process executables under $proc_root; cannot verify retired release or bridge processes are absent"
    fi
}

run_previous_bridge_v0715_scenario() {
    declare -F fail >/dev/null || {
        printf 'run_previous_bridge_v0715_scenario requires fail() from headless-v07-acceptance.sh\n' >&2
        exit 1
    }
    local sc_here="${here:-}"
    local sc_arc_dir="${arc_dir:-}"
    local sc_evidence="${evidence:-}"
    local sc_state="${state:-}"
    local sc_snapshots="${snapshots:-}"
    local sc_asset="${asset:-}"
    local sc_pins="${pins:-}"
    local sc_node_tag="${node_tag:-}"
    local sc_node_version="${node_version:-}"
    local sc_node_sha256="${node_sha256:-}"
    local sc_bridge_tag="${bridge_tag:-}"
    local sc_bridge_version="${bridge_version:-}"
    local sc_bridge_sha="${bridge_sha:-}"
    local sc_privacy_safe="${privacy_safe:-}"
    local sc_has_shard_pin="${has_shard_pin:-}"
    local sc_legacy_node_sha256="${legacy_node_sha256:-}"
    local sc_seed="${seed:-}"
    [ -n "$sc_here" ] || fail "missing parent harness variable: here"
    [ -n "$sc_arc_dir" ] || fail "missing parent harness variable: arc_dir"
    [ -n "$sc_evidence" ] || fail "missing parent harness variable: evidence"
    [ -n "$sc_state" ] || fail "missing parent harness variable: state"
    [ -n "$sc_snapshots" ] || fail "missing parent harness variable: snapshots"
    [ -n "$sc_asset" ] || fail "missing parent harness variable: asset"
    [ -n "$sc_pins" ] || fail "missing parent harness variable: pins"
    [ -n "$sc_node_tag" ] || fail "missing parent harness variable: node_tag"
    [ -n "$sc_node_version" ] || fail "missing parent harness variable: node_version"
    [ -n "$sc_node_sha256" ] || fail "missing parent harness variable: node_sha256"
    [ -n "$sc_bridge_tag" ] || fail "missing parent harness variable: bridge_tag"
    [ -n "$sc_bridge_version" ] || fail "missing parent harness variable: bridge_version"
    [ -n "$sc_bridge_sha" ] || fail "missing parent harness variable: bridge_sha"
    [ -n "$sc_privacy_safe" ] || fail "missing parent harness variable: privacy_safe"
    [ -n "$sc_has_shard_pin" ] || fail "missing parent harness variable: has_shard_pin"
    [ -n "$sc_legacy_node_sha256" ] || fail "missing parent harness variable: legacy_node_sha256"
    [ -n "$sc_seed" ] || fail "missing parent harness variable: seed"

    [ "$sc_privacy_safe" = true ] || fail "previous-bridge-v0715 requires a privacy-safe candidate pin"
    [ "$sc_has_shard_pin" = true ] || fail "previous-bridge-v0715 requires a candidate shard_worker pin"

    local total_kib available_kib disk_kib
    total_kib="$(awk '/^MemTotal:/ {print $2}' /proc/meminfo)"
    available_kib="$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo)"
    if ! [[ "$total_kib" =~ ^[0-9]+$ ]] || [ "$total_kib" -lt 14260634 ] \
        || ! [[ "$available_kib" =~ ^[0-9]+$ ]] || [ "$available_kib" -lt 6291456 ]; then
        fail "previous-bridge-v0715 needs a remote runner with 16 GiB nominal RAM and 6 GiB available memory"
    fi
    disk_kib="$(df -Pk "$sc_arc_dir" | awk 'END {print $4}')"
    if ! [[ "$disk_kib" =~ ^[0-9]+$ ]] || [ "$disk_kib" -lt 6291456 ]; then
        fail "previous-bridge-v0715 needs 6 GiB free disk for the pinned model"
    fi

    local previous_release="$sc_here/previous-release-v0715.json"
    assert_regular_file "$previous_release" "v0.7.15 previous-release fixture"
    [ "$(jq -er '.schema' "$previous_release")" = "arc.legacy-bridge.previous-release.v2" ] \
        || fail "unexpected v0.7.15 previous-release fixture schema"
    local prior_tag prior_version prior_node_tag prior_node_version
    local prior_bridge_sha256 prior_bridge_size prior_node_sha256 prior_node_size
    prior_tag="$(jq -er '.bridge_tag' "$previous_release")"
    [ "$prior_tag" = v0.7.15 ] || fail "unexpected v0.7.15 fixture bridge_tag: $prior_tag"
    prior_version="${prior_tag#v}"
    prior_node_tag="$(jq -er '.node_tag' "$previous_release")"
    [ "$prior_node_tag" = v0.8.29 ] || fail "unexpected v0.7.15 fixture node_tag: $prior_node_tag"
    prior_node_version="${prior_node_tag#v}"
    prior_bridge_sha256="$(jq -er --arg a "$sc_asset" '.assets[$a].sha256' "$previous_release")"
    prior_bridge_size="$(jq -er --arg a "$sc_asset" '.assets[$a].size' "$previous_release")"
    prior_node_sha256="$(jq -er --arg a "$sc_asset" '.node_assets[$a].sha256' "$previous_release")"
    prior_node_size="$(jq -er --arg a "$sc_asset" '.node_assets[$a].size' "$previous_release")"

    [ "$sc_bridge_tag" != "$prior_tag" ] \
        || fail "candidate bridge tag ($sc_bridge_tag) must advance beyond $prior_tag"
    [ "$sc_node_tag" != "$prior_node_tag" ] \
        || fail "candidate node tag ($sc_node_tag) must differ from $prior_node_tag"
    [ "$sc_bridge_sha" != "$prior_bridge_sha256" ] \
        || fail "candidate bridge launcher must differ from $prior_tag"
    [ "$sc_node_sha256" != "$prior_node_sha256" ] \
        || fail "candidate node digest must differ from $prior_node_tag"

    log "Install authentic $prior_tag via the unmodified v0.7.11 updater and wait for $prior_node_tag partial-shard promotion"
    mkdir -p "$sc_state/releases/$prior_tag"
    /usr/bin/curl -fsSL --retry 3 -o "$sc_state/releases/$prior_tag/$sc_asset" \
        "https://github.com/FerrumVir/arc-chain/releases/download/$prior_tag/$sc_asset"
    [ "$(stat -c %s "$sc_state/releases/$prior_tag/$sc_asset")" = "$prior_bridge_size" ] \
        || fail "the $prior_tag bridge size differs from $previous_release"
    [ "$(sha "$sc_state/releases/$prior_tag/$sc_asset")" = "$prior_bridge_sha256" ] \
        || fail "the $prior_tag bridge digest differs from $previous_release"
    chmod 0755 "$sc_state/releases/$prior_tag/$sc_asset"

    local update_lines_before started
    update_lines_before="$(log_line_count "$sc_arc_dir/auto-update.log")"
    publish_latest "$prior_tag"
    started="$(date +%s)"
    sudo systemctl start arc-updater.service
    printf '%s\n' "$(( $(date +%s) - started ))" > "$sc_evidence/v0715-install-updater-seconds.txt"
    tail -n +"$((update_lines_before + 1))" "$sc_arc_dir/auto-update.log" > "$sc_evidence/auto-update.v0715-install.log"
    grep -qF "new version available: 0.7.7 → $prior_version" "$sc_evidence/auto-update.v0715-install.log" \
        || fail "the v0.7 updater did not see the $prior_tag release"
    grep -qF "binary updated to $prior_tag" "$sc_evidence/auto-update.v0715-install.log" \
        || fail "the v0.7 updater did not install $prior_tag"
    if grep -q 'ROLLED BACK' "$sc_evidence/auto-update.v0715-install.log"; then
        fail "the v0.7 updater rolled back $prior_tag"
    fi
    grep -q 'auto-update complete' "$sc_evidence/auto-update.v0715-install.log" \
        || fail "the v0.7 updater did not complete for $prior_tag"
    [ "$(cat "$sc_arc_dir/version.txt")" = "$prior_version" ] \
        || fail "version.txt is not $prior_version after $prior_tag install"
    [ "$(sha "$sc_arc_dir/bin/arc-node")" = "$prior_bridge_sha256" ] \
        || fail "bin/arc-node is not $prior_tag after initial bridge install"
    [ "$(sha "$sc_arc_dir/bin/arc-node.prev")" = "$sc_legacy_node_sha256" ] \
        || fail "bin/arc-node.prev does not preserve v0.7.7 after $prior_tag install"

    wait_health http://127.0.0.1:9944 60 || fail "the $prior_tag bridge did not answer /health"
    local -a prior_states
    mapfile -t prior_states < <(find "$sc_arc_dir/legacy-bridge/nodes" -maxdepth 2 -name bridge-state.json -type f)
    [ "${#prior_states[@]}" = 1 ] || fail "the $prior_tag bridge must create exactly one context"
    local state_json="${prior_states[0]}"
    assert_regular_file "$state_json" "$prior_tag bridge state record"
    local node_dir node_data prior_keyfile prior_address prior_archive_record
    node_dir="$(dirname "$state_json")"
    node_data="$(jq -er '.node_data_dir' "$state_json")"
    prior_keyfile="$(jq -er '.node_keyfile' "$state_json")"
    prior_address="$(jq -er '.node_address' "$state_json")"
    prior_archive_record="$(jq -er '.archive_record' "$state_json")"
    [[ "$prior_address" =~ ^[0-9a-f]{64}$ ]] || fail "unexpected $prior_tag node address: $prior_address"
    case "$node_data" in
        "$sc_arc_dir"/legacy-bridge/nodes/headless-*/data) ;;
        *) fail "the $prior_tag bridge used an unexpected data directory: $node_data" ;;
    esac
    [ "$node_data" = "$node_dir/data" ] || fail "$prior_tag bridge-state node_data_dir disagrees with context directory"
    [ "$node_data" != "$sc_arc_dir/data" ] || fail "$prior_tag bridge reused the v0.7 data directory"

    wait_promoted_shard_worker "$prior_node_tag" "$prior_node_version" "$prior_node_sha256" "$prior_address" \
        "$sc_evidence/node-info.v0715-initial.json" "$sc_evidence/v0715-initial.argv" 600 \
        || fail "the installed $prior_tag node did not complete automatic partial-shard promotion"
    [ "$(stat -c %s "$sc_arc_dir/legacy-bridge/releases/$prior_node_tag/$sc_asset")" = "$prior_node_size" ] \
        || fail "the cached $prior_node_tag binary size differs from $previous_release"
    local_curl 5 http://127.0.0.1:9944/health > "$sc_evidence/health.v0715-initial.json"
    jq -e '.chain_participation_enabled == false and .status != "loading" and (.startup_phase // null) == null' \
        "$sc_evidence/health.v0715-initial.json" >/dev/null \
        || fail "the promoted $prior_tag partial worker did not finish loading or enabled chain participation"
    [ "$(argv_value_in "$sc_evidence/v0715-initial.argv" --threads)" = 1 ] \
        || fail "promoted $prior_tag partial worker did not pin --threads 1"
    assert_absent_path "$node_dir/compute-consent" "$prior_tag default promotion must leave compute-consent absent"
    assert_absent_path "$node_dir/compute-worker-mode" "$prior_tag default promotion must leave compute-worker-mode absent"
    assert_regular_file "$node_dir/compute-model.json" "$prior_tag verified model record"
    local prior_model_path
    prior_model_path="$(jq -er '.path' "$node_dir/compute-model.json")"
    case "$prior_model_path" in
        "$sc_arc_dir"/legacy-bridge/models/*) ;;
        *) fail "$prior_tag recorded unexpected verified model path: $prior_model_path" ;;
    esac
    assert_regular_file "$prior_model_path" "$prior_tag verified model"
    [ "$(argv_value_in "$sc_evidence/v0715-initial.argv" --model)" = "$prior_model_path" ] \
        || fail "promoted $prior_tag partial worker did not receive the verified model path"
    jq -e --arg bridge_v "$prior_version" --arg node_t "$prior_node_tag" \
        '.stake == 0 and .legacy_kind == "headless" and .bridge_version == $bridge_v and .node_release_tag == $node_t and .archive_generation == 1 and (.compute | startswith("on (partial shard, "))' \
        "$state_json" >/dev/null \
        || fail "$prior_tag bridge-state did not record promoted partial-shard state"
    grep -q 'gracefully draining observer before worker promotion' "$sc_arc_dir/legacy-bridge/bridge.log" \
        || fail "$prior_tag bridge log did not record graceful observer drain before promotion"
    assert_regular_file "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge" "original rollback binary after $prior_tag install"
    [ "$(sha "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge")" = "$sc_legacy_node_sha256" ] \
        || fail "$prior_tag did not preserve the original v0.7.7 rollback binary"
    assert_regular_file "$prior_archive_record" "v0.7 data archive record created by $prior_tag"
    local prior_archive_sha256
    prior_archive_sha256="$(sha "$prior_archive_record")"
    local pre_bridge="" snapshot
    for snapshot in "$sc_snapshots"/start-*.json; do
        [ -e "$snapshot" ] || continue
        if [ "$(jq -r '.binary_sha256' "$snapshot")" = "$prior_bridge_sha256" ] && [ -z "$pre_bridge" ]; then
            pre_bridge="$snapshot"
        fi
    done
    [ -n "$pre_bridge" ] || fail "no ExecStartPre snapshot was taken before $prior_tag first ran"
    jq -e '.entries | has("state.wal")' "$pre_bridge" >/dev/null || fail "the pre-bridge snapshot holds no v0.7 WAL"
    cp "$pre_bridge" "$sc_evidence/v07-data.pre-bridge.json"
    assert_absent_path "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag" "cold candidate release cache must be absent before upgrade"

    log "Direct live upgrade from active $prior_tag ($prior_node_tag) partial worker to $sc_bridge_tag ($sc_node_tag)"
    stop_arc_node_cleanly "snapshot before $prior_tag direct upgrade"
    assert_regular_file "$prior_keyfile" "private key before $prior_tag upgrade"
    assert_regular_file "$node_data/genesis.network-hash" "genesis binding before $prior_tag upgrade"
    assert_regular_file "$node_dir/compute-model.json" "model record before $prior_tag upgrade"
    assert_regular_file "$node_data/state.wal" "state WAL before $prior_tag upgrade"
    [ -s "$node_data/state.wal" ] || fail "the $prior_tag node has no persistent WAL to preserve"
    [ "$(stat -c %s "$node_data/state.wal")" -le 8388608 ] || fail "the isolated $prior_tag WAL exceeds 8 MiB"
    cp "$node_data/state.wal" "$sc_evidence/prior-v0715-state.wal"
    printf 'preserve-v0715-direct-upgrade-data\n' > "$node_data/bridge-upgrade-preservation.txt"
    local prior_key_sha256 prior_genesis_sha256 prior_model_record_sha256
    prior_key_sha256="$(sha "$prior_keyfile")"
    prior_genesis_sha256="$(sha "$node_data/genesis.network-hash")"
    prior_model_record_sha256="$(sha "$node_dir/compute-model.json")"
    cp "$state_json" "$sc_evidence/prior-v0715-bridge-state.json"

    sudo systemctl start arc-node.service
    wait_promoted_shard_worker "$prior_node_tag" "$prior_node_version" "$prior_node_sha256" "$prior_address" \
        "$sc_evidence/node-info.v0715-active-before-upgrade.json" "$sc_evidence/v0715-active-before-upgrade.argv" 600 \
        || fail "the restarted $prior_tag partial worker did not become active before upgrade"
    local_curl 5 http://127.0.0.1:9944/health > "$sc_evidence/health.v0715-active-before-upgrade.json"
    jq -e '.chain_participation_enabled == false and .status != "loading" and (.startup_phase // null) == null' \
        "$sc_evidence/health.v0715-active-before-upgrade.json" >/dev/null \
        || fail "the restarted $prior_tag partial worker did not reach ready non-loading health"
    local prior_live_pid
    prior_live_pid="$(main_pid)"
    [ -n "$prior_live_pid" ] || fail "restarted $prior_tag partial worker has empty MainPID"
    [ "$prior_live_pid" != 0 ] || fail "restarted $prior_tag partial worker has MainPID=0"
    printf '%s\n' "$prior_live_pid" > "$sc_evidence/v0715-active-before-upgrade.pid"
    assert_absent_path "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag" "cold candidate release cache must remain absent before updater run"

    update_lines_before="$(log_line_count "$sc_arc_dir/auto-update.log")"
    publish_latest "$sc_bridge_tag"
    started="$(date +%s)"
    sudo systemctl start arc-updater.service
    printf '%s\n' "$(( $(date +%s) - started ))" > "$sc_evidence/v0715-direct-update-seconds.txt"
    tail -n +"$((update_lines_before + 1))" "$sc_arc_dir/auto-update.log" > "$sc_evidence/auto-update.candidate-partial.log"
    grep -qF "new version available: $prior_version → $sc_bridge_version" "$sc_evidence/auto-update.candidate-partial.log" \
        || fail "the v0.7 updater did not see the $sc_bridge_tag release from $prior_version"
    grep -qF "binary updated to $sc_bridge_tag" "$sc_evidence/auto-update.candidate-partial.log" \
        || fail "the v0.7 updater did not install $sc_bridge_tag"
    if grep -q 'ROLLED BACK' "$sc_evidence/auto-update.candidate-partial.log" || grep -q 'ROLLED BACK' "$sc_arc_dir/auto-update.log"; then
        fail "the v0.7 updater's 30-second health check rolled back $sc_bridge_tag"
    fi
    grep -q 'auto-update complete' "$sc_evidence/auto-update.candidate-partial.log" \
        || fail "the v0.7 updater did not complete cleanly for $sc_bridge_tag"
    [ "$(cat "$sc_arc_dir/version.txt")" = "$sc_bridge_version" ] \
        || fail "version.txt is not $sc_bridge_version after direct upgrade"
    [ "$(sha "$sc_arc_dir/bin/arc-node")" = "$sc_bridge_sha" ] \
        || fail "bin/arc-node digest does not match candidate $sc_bridge_tag"
    [ "$(sha "$sc_arc_dir/bin/arc-node.prev")" = "$prior_bridge_sha256" ] \
        || fail "bin/arc-node.prev does not match prior $prior_tag launcher"

    wait_promoted_shard_worker "$sc_node_tag" "$sc_node_version" "$sc_node_sha256" "$prior_address" \
        "$sc_evidence/node-info.candidate-partial.json" "$sc_evidence/candidate-partial.argv" 600 \
        || fail "candidate $sc_node_tag partial worker did not complete local startup after direct upgrade"
    local_curl 5 http://127.0.0.1:9944/health > "$sc_evidence/health.candidate-partial.json"
    jq -e '.chain_participation_enabled == false and .status != "loading" and (.startup_phase // null) == null' \
        "$sc_evidence/health.candidate-partial.json" >/dev/null \
        || fail "candidate $sc_node_tag partial worker did not reach ready non-loading health"
    local candidate_pid candidate_exe
    candidate_pid="$(main_pid)"
    [ -n "$candidate_pid" ] || fail "candidate $sc_node_tag partial worker has empty MainPID"
    [ "$candidate_pid" != 0 ] || fail "candidate $sc_node_tag partial worker has MainPID=0"
    printf '%s\n' "$candidate_pid" > "$sc_evidence/candidate-partial.pid"
    candidate_exe="$(readlink "/proc/$candidate_pid/exe")"
    [ "$candidate_exe" = "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag/$sc_asset" ] \
        || fail "unexpected candidate partial worker executable $candidate_exe"
    [ "$(sha "$candidate_exe")" = "$sc_node_sha256" ] \
        || fail "running candidate partial worker digest does not match $sc_node_tag"
    assert_no_running_node_release "$sc_arc_dir" "$prior_node_tag" "$sc_asset" "after $prior_tag direct partial-worker upgrade"

    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --stake)" = 0 ] \
        || fail "candidate partial worker --stake is not 0"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --min-stake)" = 0 ] \
        || fail "candidate partial worker --min-stake is not 0"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --data-dir)" = "$node_data" ] \
        || fail "candidate partial worker --data-dir disagrees with bridge-state.json"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --rpc)" = 127.0.0.1:9944 ] \
        || fail "candidate partial worker RPC is not loopback-only"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --validator-key-file)" = "$prior_keyfile" ] \
        || fail "candidate partial worker --validator-key-file disagrees with bridge-state.json"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --seeds-file)" = "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag/testnet-seeds.txt" ] \
        || fail "candidate partial worker did not bind the pinned $sc_node_tag seeds file"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --genesis)" = "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag/genesis.toml" ] \
        || fail "candidate partial worker did not bind the pinned $sc_node_tag genesis file"
    grep -qx -- --community-shard-worker "$sc_evidence/candidate-partial.argv" \
        || fail "candidate direct upgrade did not select partial shards"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --threads)" = 1 ] \
        || fail "candidate partial worker did not pin --threads 1"
    local shard_budget binding forbidden
    shard_budget="$(argv_value_in "$sc_evidence/candidate-partial.argv" --community-shard-max-working-set-bytes)"
    [[ "$shard_budget" =~ ^[1-9][0-9]*$ ]] \
        || fail "candidate partial worker has invalid --community-shard-max-working-set-bytes: $shard_budget"
    for binding in coordinator-url:coordinator_url coordinator-id:coordinator_id transaction-domain:transaction_domain expected-model-id:expected_model_id; do
        [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" "--community-shard-${binding%%:*}")" = "$(jq -er --arg field "${binding#*:}" '.shard_worker[$field]' "$sc_pins")" ] \
            || fail "candidate partial worker has the wrong $binding pin"
    done
    for forbidden in --validator-seed --insecure-dev-validator-seed --shard-range --full-integer-worker --community-mode --community-rpc-url --no-community --no-model-autodiscovery; do
        if grep -qx -- "$forbidden" "$sc_evidence/candidate-partial.argv"; then
            fail "candidate partial worker passed forbidden flag $forbidden"
        fi
    done

    assert_absent_path "$node_dir/compute-consent" "direct upgrade must keep compute-consent absent"
    assert_absent_path "$node_dir/compute-worker-mode" "direct upgrade must keep compute-worker-mode absent"
    assert_regular_file "$node_dir/compute-model.json" "verified model record after direct upgrade"
    [ "$(sha "$node_dir/compute-model.json")" = "$prior_model_record_sha256" ] \
        || fail "direct upgrade modified the verified model record"
    [ "$(jq -er '.path' "$node_dir/compute-model.json")" = "$prior_model_path" ] \
        || fail "direct upgrade changed the recorded model path"
    assert_regular_file "$prior_model_path" "reused verified model after direct upgrade"
    [ "$(argv_value_in "$sc_evidence/candidate-partial.argv" --model)" = "$prior_model_path" ] \
        || fail "candidate partial worker did not reuse the verified model path"

    local -a upgraded_states
    mapfile -t upgraded_states < <(find "$sc_arc_dir/legacy-bridge/nodes" -maxdepth 2 -name bridge-state.json -type f)
    [ "${#upgraded_states[@]}" = 1 ] || fail "direct upgrade must keep exactly one bridge context"
    [ "${upgraded_states[0]}" = "$state_json" ] || fail "direct upgrade replaced the existing bridge context"
    assert_regular_file "$state_json" "bridge state record after direct upgrade"
    jq -e --arg bridge_v "$sc_bridge_version" --arg node_t "$sc_node_tag" \
        --arg addr "$prior_address" --arg data "$node_data" --arg key "$prior_keyfile" \
        --arg archive "$prior_archive_record" \
        '.stake == 0 and .legacy_kind == "headless" and .community_registration == true and .bridge_version == $bridge_v and .node_release_tag == $node_t and .node_address == $addr and .node_data_dir == $data and .node_keyfile == $key and .archive_record == $archive and .archive_generation == 1 and (.compute | startswith("on (partial shard, "))' \
        "$state_json" >/dev/null \
        || fail "bridge-state after direct upgrade did not preserve identity, data, archive, or partial-shard compute state"
    assert_regular_file "$prior_keyfile" "private key after direct upgrade"
    [ "$(sha "$prior_keyfile")" = "$prior_key_sha256" ] \
        || fail "direct upgrade rewrote the existing private key"
    assert_regular_file "$node_data/genesis.network-hash" "genesis binding after direct upgrade"
    [ "$(sha "$node_data/genesis.network-hash")" = "$prior_genesis_sha256" ] \
        || fail "direct upgrade changed the persisted genesis binding"
    [ "$(cat "$node_data/bridge-upgrade-preservation.txt")" = preserve-v0715-direct-upgrade-data ] \
        || fail "direct upgrade discarded existing bridge node data"
    assert_wal_prefix_preserved "$sc_evidence/prior-v0715-state.wal" "$node_data/state.wal" "v0.7.15 direct partial-worker upgrade"
    cp "$state_json" "$sc_evidence/candidate-partial-bridge-state.json"

    assert_regular_file "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge" "original rollback binary after direct upgrade"
    [ "$(sha "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge")" = "$sc_legacy_node_sha256" ] \
        || fail "direct upgrade replaced the original v0.7.7 rollback binary"
    assert_regular_file "$prior_archive_record" "v0.7 archive record after direct upgrade"
    [ "$(sha "$prior_archive_record")" = "$prior_archive_sha256" ] \
        || fail "direct upgrade altered the v0.7 archive record"
    assert_absent_path "$sc_arc_dir/data/genesis.network-hash" "candidate v0.8 touched the v0.7 data directory"
    python3 "$sc_here/snapshot_tree.py" snapshot --root "$sc_arc_dir/data" --out "$sc_evidence/v07-data.after-candidate-partial.json"
    python3 "$sc_here/snapshot_tree.py" compare "$pre_bridge" "$sc_evidence/v07-data.after-candidate-partial.json" \
        || fail "the v0.7 data directory changed after $prior_tag direct upgrade"
    "$sc_arc_dir/bin/arc-node" --legacy-bridge-verify-archive --hash > "$sc_evidence/verify-archive.after-candidate-partial.txt"
    "$sc_arc_dir/bin/arc-node" --legacy-bridge-status > "$sc_evidence/status.after-candidate-partial.txt"
    grep -Eq '^  stake: +0$' "$sc_evidence/status.after-candidate-partial.txt" \
        || fail "legacy-bridge-status does not report stake 0 after direct upgrade"
    if grep -rqF --exclude-dir=models -- "$sc_seed" "$sc_arc_dir/legacy-bridge" "$sc_evidence/candidate-partial.argv"; then
        fail "the v0.7 seed leaked into bridge output or candidate partial worker argv"
    fi

    local_curl 5 http://127.0.0.1:9944/inference/readiness > "$sc_evidence/candidate-partial-isolated-readiness.json"
    jq -e --arg profile 'INT8 integer (per-row, cross-platform deterministic)' \
        '.schema == "arc.inference.readiness.v1" and .safe_to_dispatch == false and .community_dispatch_ready == false and .local_model_ready == false and .sharded_pipeline_ready == false and .live_community_workers == 0 and .model_id == null and .required_community_execution_profile == $profile and .mutation_free_observation == true' \
        "$sc_evidence/candidate-partial-isolated-readiness.json" >/dev/null \
        || fail "the isolated candidate partial worker returned an invalid or falsely ready inference readiness snapshot"

    log "Explicit compute opt-out on $prior_tag persists across live observer upgrade to $sc_bridge_tag"
    stop_arc_node_cleanly "stop candidate before $prior_tag opt-out scenario"
    install -m 0755 "$sc_state/releases/$prior_tag/$sc_asset" "$sc_arc_dir/bin/arc-node"
    printf '%s\n' "$prior_version" > "$sc_arc_dir/version.txt"
    "$sc_arc_dir/bin/arc-node" --legacy-bridge-compute off > "$sc_evidence/v0715-optout-command.txt"
    assert_regular_file "$node_dir/compute-consent" "$prior_tag explicit compute opt-out file"
    [ "$(cat "$node_dir/compute-consent")" = no ] \
        || fail "$prior_tag --legacy-bridge-compute off did not record no"
    assert_absent_path "$node_dir/compute-worker-mode" "$prior_tag opt-out must not create compute-worker-mode"

    sudo systemctl start arc-node.service
    wait_node_info "$sc_evidence/node-info.v0715-optout.json" "$prior_node_version" "$prior_address" 60 \
        || fail "the $prior_tag opted-out observer did not complete local startup"
    assert_running_node "$prior_node_tag" "$prior_node_version" "$prior_node_sha256" "$prior_address" \
        "$sc_evidence/node-info.v0715-optout.check.json" "$sc_evidence/v0715-optout.argv"
    assert_no_running_node_release "$sc_arc_dir" "$sc_node_tag" "$sc_asset" "before $prior_tag opted-out observer upgrade"
    local prior_observer_pid
    prior_observer_pid="$(running_node_pid "$prior_node_tag")" \
        || fail "no active $prior_node_tag observer process before opt-out upgrade"
    [ "$prior_observer_pid" = "$(main_pid)" ] \
        || fail "an explicitly opted-out $prior_tag observer must exec directly without a supervisor"
    grep -qx -- --community-mode "$sc_evidence/v0715-optout.argv" \
        || fail "$prior_tag opted-out observer did not pass --community-mode"
    grep -qx -- --no-model-autodiscovery "$sc_evidence/v0715-optout.argv" \
        || fail "$prior_tag opted-out observer did not pass --no-model-autodiscovery"
    for forbidden in --model --community-shard-worker --full-integer-worker --no-community; do
        if grep -qx -- "$forbidden" "$sc_evidence/v0715-optout.argv"; then
            fail "$prior_tag opted-out observer passed forbidden flag $forbidden"
        fi
    done

    update_lines_before="$(log_line_count "$sc_arc_dir/auto-update.log")"
    publish_latest "$sc_bridge_tag"
    started="$(date +%s)"
    sudo systemctl start arc-updater.service
    printf '%s\n' "$(( $(date +%s) - started ))" > "$sc_evidence/v0715-optout-update-seconds.txt"
    tail -n +"$((update_lines_before + 1))" "$sc_arc_dir/auto-update.log" > "$sc_evidence/auto-update.candidate-optout.log"
    grep -qF "new version available: $prior_version → $sc_bridge_version" "$sc_evidence/auto-update.candidate-optout.log" \
        || fail "the v0.7 updater did not see the $sc_bridge_tag release during opted-out upgrade"
    grep -qF "binary updated to $sc_bridge_tag" "$sc_evidence/auto-update.candidate-optout.log" \
        || fail "the v0.7 updater did not install $sc_bridge_tag during opted-out upgrade"
    if grep -q 'ROLLED BACK' "$sc_evidence/auto-update.candidate-optout.log" || grep -q 'ROLLED BACK' "$sc_arc_dir/auto-update.log"; then
        fail "the v0.7 updater rolled back $sc_bridge_tag during opted-out upgrade"
    fi
    grep -q 'auto-update complete' "$sc_evidence/auto-update.candidate-optout.log" \
        || fail "the v0.7 updater did not complete cleanly for opted-out $sc_bridge_tag upgrade"
    [ "$(cat "$sc_arc_dir/version.txt")" = "$sc_bridge_version" ] \
        || fail "version.txt is not $sc_bridge_version after opted-out upgrade"
    [ "$(sha "$sc_arc_dir/bin/arc-node")" = "$sc_bridge_sha" ] \
        || fail "bin/arc-node is not candidate $sc_bridge_tag after opted-out upgrade"
    [ "$(sha "$sc_arc_dir/bin/arc-node.prev")" = "$prior_bridge_sha256" ] \
        || fail "bin/arc-node.prev does not match $prior_tag after opted-out upgrade"

    wait_node_info "$sc_evidence/node-info.candidate-optout.json" "$sc_node_version" "$prior_address" 60 \
        || fail "candidate $sc_node_tag opted-out observer did not complete local startup"
    assert_running_node "$sc_node_tag" "$sc_node_version" "$sc_node_sha256" "$prior_address" \
        "$sc_evidence/node-info.candidate-optout.check.json" "$sc_evidence/candidate-optout.argv"
    assert_no_running_node_release "$sc_arc_dir" "$prior_node_tag" "$sc_asset" "after $prior_tag opted-out observer upgrade"
    local candidate_observer_pid
    candidate_observer_pid="$(running_node_pid "$sc_node_tag")" \
        || fail "no active candidate $sc_node_tag observer process after opt-out upgrade"
    [ "$candidate_observer_pid" = "$(main_pid)" ] \
        || fail "candidate opted-out observer must exec directly without a supervisor"
    local_curl 5 http://127.0.0.1:9944/health > "$sc_evidence/health.candidate-optout.json"
    jq -e '.chain_participation_enabled == false and .status != "loading" and (.startup_phase // null) == null' \
        "$sc_evidence/health.candidate-optout.json" >/dev/null \
        || fail "candidate opted-out observer did not finish loading or enabled chain participation"
    [ "$(argv_value_in "$sc_evidence/candidate-optout.argv" --stake)" = 0 ] \
        || fail "candidate opted-out observer --stake is not 0"
    [ "$(argv_value_in "$sc_evidence/candidate-optout.argv" --min-stake)" = 0 ] \
        || fail "candidate opted-out observer --min-stake is not 0"
    [ "$(argv_value_in "$sc_evidence/candidate-optout.argv" --data-dir)" = "$node_data" ] \
        || fail "candidate opted-out observer --data-dir disagrees with bridge-state.json"
    [ "$(argv_value_in "$sc_evidence/candidate-optout.argv" --validator-key-file)" = "$prior_keyfile" ] \
        || fail "candidate opted-out observer --validator-key-file disagrees with bridge-state.json"
    [ "$(argv_value_in "$sc_evidence/candidate-optout.argv" --seeds-file)" = "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag/testnet-seeds.txt" ] \
        || fail "candidate opted-out observer did not bind the pinned $sc_node_tag seeds file"
    [ "$(argv_value_in "$sc_evidence/candidate-optout.argv" --genesis)" = "$sc_arc_dir/legacy-bridge/releases/$sc_node_tag/genesis.toml" ] \
        || fail "candidate opted-out observer did not bind the pinned $sc_node_tag genesis file"
    grep -qx -- --community-mode "$sc_evidence/candidate-optout.argv" \
        || fail "candidate opted-out observer did not pass --community-mode"
    grep -qx -- --no-model-autodiscovery "$sc_evidence/candidate-optout.argv" \
        || fail "candidate opted-out observer did not pass --no-model-autodiscovery"
    [ "$(grep -cx -- --community-rpc-url "$sc_evidence/candidate-optout.argv")" = "$(jq -er '.community_rpc_origins | length' "$sc_pins")" ] \
        || fail "candidate opted-out observer was not given every pinned community origin"
    for forbidden in --validator-seed --insecure-dev-validator-seed --shard-range --model --community-shard-worker --full-integer-worker --no-community; do
        if grep -qx -- "$forbidden" "$sc_evidence/candidate-optout.argv"; then
            fail "candidate opted-out observer passed forbidden flag $forbidden"
        fi
    done

    assert_regular_file "$node_dir/compute-consent" "compute-consent after opted-out upgrade"
    [ "$(cat "$node_dir/compute-consent")" = no ] \
        || fail "candidate upgrade discarded explicit compute opt-out"
    assert_absent_path "$node_dir/compute-worker-mode" "opted-out upgrade must not create compute-worker-mode"
    assert_regular_file "$node_dir/compute-model.json" "verified model record preserved during opted-out upgrade"
    [ "$(sha "$node_dir/compute-model.json")" = "$prior_model_record_sha256" ] \
        || fail "opted-out upgrade modified the verified model record"
    assert_regular_file "$prior_keyfile" "private key after opted-out upgrade"
    [ "$(sha "$prior_keyfile")" = "$prior_key_sha256" ] \
        || fail "opted-out upgrade rewrote the existing private key"
    assert_regular_file "$node_data/genesis.network-hash" "genesis binding after opted-out upgrade"
    [ "$(sha "$node_data/genesis.network-hash")" = "$prior_genesis_sha256" ] \
        || fail "opted-out upgrade changed the persisted genesis binding"
    [ "$(cat "$node_data/bridge-upgrade-preservation.txt")" = preserve-v0715-direct-upgrade-data ] \
        || fail "opted-out upgrade discarded existing bridge node data"
    assert_wal_prefix_preserved "$sc_evidence/prior-v0715-state.wal" "$node_data/state.wal" "v0.7.15 opted-out observer upgrade"
    assert_regular_file "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge" "original rollback binary after opted-out upgrade"
    [ "$(sha "$sc_arc_dir/legacy-bridge/preserved/arc-node.before-bridge")" = "$sc_legacy_node_sha256" ] \
        || fail "opted-out upgrade replaced the original v0.7.7 rollback binary"
    assert_regular_file "$prior_archive_record" "v0.7 archive record after opted-out upgrade"
    [ "$(sha "$prior_archive_record")" = "$prior_archive_sha256" ] \
        || fail "opted-out upgrade altered the v0.7 archive record"
    jq -e --arg bridge_v "$sc_bridge_version" --arg node_t "$sc_node_tag" \
        --arg addr "$prior_address" --arg data "$node_data" --arg key "$prior_keyfile" \
        --arg archive "$prior_archive_record" \
        '.stake == 0 and .legacy_kind == "headless" and .community_registration == true and .bridge_version == $bridge_v and .node_release_tag == $node_t and .node_address == $addr and .node_data_dir == $data and .node_keyfile == $key and .archive_record == $archive and .archive_generation == 1 and (.compute | startswith("off:"))' \
        "$state_json" >/dev/null \
        || fail "bridge-state after opted-out upgrade did not preserve identity, data, archive, or observer compute state"
    python3 "$sc_here/snapshot_tree.py" snapshot --root "$sc_arc_dir/data" --out "$sc_evidence/v07-data.after-candidate-optout.json"
    python3 "$sc_here/snapshot_tree.py" compare "$pre_bridge" "$sc_evidence/v07-data.after-candidate-optout.json" \
        || fail "the v0.7 data directory changed after $prior_tag opted-out upgrade"
    if grep -rqF --exclude-dir=models -- "$sc_seed" "$sc_arc_dir/legacy-bridge" "$sc_evidence/candidate-optout.argv"; then
        fail "the v0.7 seed leaked into bridge output or candidate observer argv"
    fi
    cp "$state_json" "$sc_evidence/candidate-optout-bridge-state.json"
    stop_arc_node_cleanly "final clean stop after $prior_tag direct upgrade acceptance"
    log "PASS: authentic $prior_tag ($prior_node_tag) upgraded directly to $sc_bridge_tag ($sc_node_tag) under partial-shard default and explicit opt-out; identity, data, WAL, rollback binary, and v0.7 archive preserved"
}
