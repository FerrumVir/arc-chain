#!/usr/bin/env bash
set -uo pipefail

TEST_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH='' cd -- "$TEST_DIR/../.." && pwd)"
# shellcheck source=/dev/null
. "$TEST_DIR/helpers/testlib.sh"

INSTALLER="$REPO_ROOT/install.sh"
HOST_UID="$(id -u)"
CANONICAL_SHA256=08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa
CANONICAL_FILENAME=llama-2-7b-chat.Q4_K_M.gguf
CANONICAL_CACHE_REL="models/canonical-sha256-$CANONICAL_SHA256/$CANONICAL_FILENAME"
CANONICAL_PARTIAL_REL="models/canonical-sha256-$CANONICAL_SHA256/.${CANONICAL_FILENAME}.${CANONICAL_SHA256:0:16}.part"
CANONICAL_QUARANTINE_REL="models/canonical-sha256-$CANONICAL_SHA256/.${CANONICAL_FILENAME}.corrupt"
CANONICAL_MARKER_REL="models/canonical-sha256-$CANONICAL_SHA256/.arc-managed-canonical-model"
CANONICAL_MODEL_URL=https://huggingface.co/TheBloke/Llama-2-7B-Chat-GGUF/resolve/191239b3e26b2882fb562ffccdd1cf0f65402adb/llama-2-7b-chat.Q4_K_M.gguf

CANONICAL_ASSETS='
arc-node-linux-x86_64
arc-cli-linux-x86_64
arc-node-linux-arm64
arc-cli-linux-arm64
arc-node-macos-arm64
arc-cli-macos-arm64
arc-node-macos-x86_64
arc-cli-macos-x86_64
arc-node-windows-x86_64.exe
arc-cli-windows-x86_64.exe
'
CUTOVER_ASSETS='
arc-cutover-policy.json
arc-legacy-maintenance-boundary.json
arc-recovery-checkpoint-descriptor.json
'

ACTIVE_SANDBOXES=""
NEW_SANDBOX=""
cleanup_sandboxes() {
    local sandbox
    for sandbox in $ACTIVE_SANDBOXES; do
        [ -n "$sandbox" ] && rm -rf "$sandbox"
    done
}
trap cleanup_sandboxes EXIT

canonical_pairs_for_version() {
    local version="$1" asset
    for asset in $CANONICAL_ASSETS; do
        printf '%s/%s ' "$version" "$asset"
    done
    printf '%s/SHA256SUMS %s/SHA256SUMS.sig %s/install.sh %s/testnet-seeds.txt %s/genesis.toml ' \
        "$version" "$version" "$version" "$version" "$version"
    for asset in $CUTOVER_ASSETS; do
        printf '%s/%s ' "$version" "$asset"
    done
    printf '\n'
}

file_sha256() {
    local file="$1"
    if [ -x /usr/bin/sha256sum ]; then
        /usr/bin/sha256sum "$file" | awk '{print $1}'
    elif [ -x /bin/sha256sum ]; then
        /bin/sha256sum "$file" | awk '{print $1}'
    else
        /usr/bin/shasum -a 256 "$file" | awk '{print $1}'
    fi
}

file_mode() {
    local file="$1"
    /usr/bin/stat -c '%a' "$file" 2>/dev/null || /usr/bin/stat -f '%Lp' "$file"
}

new_sandbox() {
    local sandbox sandbox_root mock_bin command_name
    sandbox_root="${ARC_INSTALLER_TEST_TMPDIR:-$HOME}"
    sandbox="$(mktemp -d "$sandbox_root/.arc-auto-model.XXXXXX")"
    sandbox="$(CDPATH='' cd -- "$sandbox" && pwd -P)"
    ACTIVE_SANDBOXES="$ACTIVE_SANDBOXES $sandbox"
    mkdir -p "$sandbox/home" "$sandbox/bin" "$sandbox/tmp"
    chmod 755 "$sandbox" "$sandbox/home"
    : >"$sandbox/curl.log"
    : >"$sandbox/node-args.log"
    : >"$sandbox/preflight.log"
    : >"$sandbox/as-target.log"
    : >"$sandbox/service.log"
    : >"$sandbox/owner.log"
    : >"$sandbox/model-curl-env.log"
    printf 'MemTotal:       16777216 kB\nMemAvailable:   12582912 kB\n' >"$sandbox/proc-meminfo"

    mock_bin="$sandbox/bin"
    cp "$TEST_DIR/helpers/mock-curl.sh" "$mock_bin/curl"
    cp "$TEST_DIR/helpers/mock-platform-command.sh" "$mock_bin/platform-command"
    chmod +x "$mock_bin/curl" "$mock_bin/platform-command"
    for command_name in uname sleep free df sha256sum sysctl vm_stat openssl ssh-keygen hostname id getent chown stat runuser sudo systemctl launchctl ps; do
        ln -s platform-command "$mock_bin/$command_name"
    done
    NEW_SANDBOX="$sandbox"
}

reset_auto_model_test_env() {
    INSTALLER_OVERRIDE_UNDER_TEST=""
    ARC_DIR_UNDER_TEST=""
    ARC_NODE_VERSION_UNDER_TEST=""
    ARC_WORKER_MODE_UNDER_TEST=""
    ARC_COMPUTE_ENABLED_IS_SET_UNDER_TEST="false"
    ARC_COMPUTE_ENABLED_UNDER_TEST=""
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST=""
    MOCK_INSTALL_SH_SOURCE_FILE_UNDER_TEST="$INSTALLER"
    MOCK_TINY_CANONICAL_MODEL_UNDER_TEST="true"
    MOCK_DF_AVAIL_KIB_UNDER_TEST="20971520"
    MOCK_DF_FAIL_UNDER_TEST="false"
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST="ok"
    MOCK_MODEL_DOWNLOAD_STATE_DIR_UNDER_TEST=""
    MOCK_MODEL_PARTIAL_BYTES_UNDER_TEST=""
    MOCK_MODEL_ASSERT_SERVICE_UNTOUCHED_UNDER_TEST="false"
    MOCK_MODEL_PATH_MATCH_UNDER_TEST=""
    MOCK_MODEL_PATH_UID_UNDER_TEST=""
    MOCK_MODEL_POST_DOWNLOAD_MEMINFO_SOURCE_UNDER_TEST=""
    MOCK_MODEL_POST_DOWNLOAD_MEMINFO_TARGET_UNDER_TEST=""
    MOCK_SHARD_ADMITTED_LAYERS_UNDER_TEST=""
    MOCK_SHARD_CHECK_EXIT_CODE_UNDER_TEST="0"
    MOCK_SHARD_REPORT_MODEL_ID_UNDER_TEST=""
    MOCK_CURRENT_UID_UNDER_TEST="$HOST_UID"
    MOCK_CURRENT_USER_UNDER_TEST="arc-community-test"
    MOCK_TARGET_USER_UNDER_TEST="arc-community-test"
    MOCK_TARGET_UID_UNDER_TEST="$HOST_UID"
    MOCK_TARGET_GROUP_UNDER_TEST="arc-community-test"
    MOCK_HEALTH_PORT_UNDER_TEST=""
    MOCK_HEALTH_STATUS_UNDER_TEST="ok"
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST="false"
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST="false"
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST="false"
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST="false"
    MOCK_LAUNCHD_NODE_LOADED_UNDER_TEST="false"
    MOCK_LAUNCHD_NODE_DISABLED_UNDER_TEST="false"
    MOCK_LAUNCHD_UPDATER_LOADED_UNDER_TEST="false"
    MOCK_LAUNCHD_UPDATER_DISABLED_UNDER_TEST="false"
    GITHUB_TOKEN_UNDER_TEST=""
    GH_TOKEN_UNDER_TEST=""
    CURL_HOME_UNDER_TEST=""
}

invoke_auto_installer() {
    local sandbox="$1" os="$2" arch="$3" fixture="$4" version="$5"
    shift 5
    local target_uid="${MOCK_TARGET_UID_UNDER_TEST:-$HOST_UID}"
    local current_user="${MOCK_CURRENT_USER_UNDER_TEST:-arc-community-test}"
    local target_user="${MOCK_TARGET_USER_UNDER_TEST:-arc-community-test}"
    local env_args=(
        PATH="$sandbox/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        HOME="$sandbox/home"
        USER="$current_user"
        ARC_DIR="${ARC_DIR_UNDER_TEST:-$sandbox/arc}"
        ARC_NODE_VERSION="${ARC_NODE_VERSION_UNDER_TEST:-}"
        TEST_UNAME_S="$os"
        TEST_UNAME_M="$arch"
        MOCK_RELEASE_FILE="$fixture"
        MOCK_AVAILABLE_ASSETS="$(canonical_pairs_for_version "$version")"
        MOCK_CHECKSUM_ASSETS="$CANONICAL_ASSETS $CUTOVER_ASSETS testnet-seeds.txt genesis.toml install.sh"
        MOCK_INSTALL_SH_SOURCE_FILE="${MOCK_INSTALL_SH_SOURCE_FILE_UNDER_TEST:-$INSTALLER}"
        MOCK_TINY_CANONICAL_MODEL="${MOCK_TINY_CANONICAL_MODEL_UNDER_TEST:-true}"
        MOCK_DF_AVAIL_KIB="${MOCK_DF_AVAIL_KIB_UNDER_TEST:-20971520}"
        MOCK_DF_FAIL="${MOCK_DF_FAIL_UNDER_TEST:-false}"
        MOCK_MODEL_DOWNLOAD_MODE="${MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST:-ok}"
        MOCK_MODEL_DOWNLOAD_STATE_DIR="${MOCK_MODEL_DOWNLOAD_STATE_DIR_UNDER_TEST:-}"
        MOCK_MODEL_PARTIAL_BYTES="${MOCK_MODEL_PARTIAL_BYTES_UNDER_TEST:-}"
        MOCK_MODEL_CURL_ENV_LOG="$sandbox/model-curl-env.log"
        MOCK_MODEL_ASSERT_SERVICE_UNTOUCHED="${MOCK_MODEL_ASSERT_SERVICE_UNTOUCHED_UNDER_TEST:-false}"
        MOCK_MODEL_PATH_MATCH="${MOCK_MODEL_PATH_MATCH_UNDER_TEST:-}"
        MOCK_MODEL_PATH_UID="${MOCK_MODEL_PATH_UID_UNDER_TEST:-}"
        MOCK_MODEL_POST_DOWNLOAD_MEMINFO_SOURCE="${MOCK_MODEL_POST_DOWNLOAD_MEMINFO_SOURCE_UNDER_TEST:-}"
        MOCK_MODEL_POST_DOWNLOAD_MEMINFO_TARGET="${MOCK_MODEL_POST_DOWNLOAD_MEMINFO_TARGET_UNDER_TEST:-}"
        MOCK_SHARD_ADMITTED_LAYERS="${MOCK_SHARD_ADMITTED_LAYERS_UNDER_TEST:-}"
        MOCK_SHARD_CHECK_EXIT_CODE="${MOCK_SHARD_CHECK_EXIT_CODE_UNDER_TEST:-0}"
        MOCK_SHARD_REPORT_MODEL_ID="${MOCK_SHARD_REPORT_MODEL_ID_UNDER_TEST:-}"
        MOCK_CURL_LOG="$sandbox/curl.log"
        MOCK_SERVICE_LOG="$sandbox/service.log"
        MOCK_OWNER_LOG="$sandbox/owner.log"
        MOCK_CURRENT_UID="${MOCK_CURRENT_UID_UNDER_TEST:-$HOST_UID}"
        MOCK_CURRENT_USER="$current_user"
        MOCK_TARGET_USER="$target_user"
        MOCK_TARGET_UID="$target_uid"
        MOCK_TARGET_GROUP="${MOCK_TARGET_GROUP_UNDER_TEST:-$target_user}"
        MOCK_INSTALL_MARKER_UID="$target_uid"
        MOCK_WORKER_POLICY_UID="$target_uid"
        MOCK_TARGET_HOME="$sandbox/home"
        MOCK_HEALTH_PORT="${MOCK_HEALTH_PORT_UNDER_TEST:-}"
        MOCK_HEALTH_STATUS="${MOCK_HEALTH_STATUS_UNDER_TEST:-ok}"
        MOCK_RELEASE_COMMIT=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
        MOCK_SYSTEMD_NODE_ACTIVE="${MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST:-false}"
        MOCK_SYSTEMD_NODE_ENABLED="${MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST:-false}"
        MOCK_SYSTEMD_UPDATER_ACTIVE="${MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST:-false}"
        MOCK_SYSTEMD_UPDATER_ENABLED="${MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST:-false}"
        MOCK_SYSTEMD_STATE_DIR="$sandbox/systemd-state"
        MOCK_LAUNCHD_NODE_LOADED="${MOCK_LAUNCHD_NODE_LOADED_UNDER_TEST:-false}"
        MOCK_LAUNCHD_NODE_DISABLED="${MOCK_LAUNCHD_NODE_DISABLED_UNDER_TEST:-false}"
        MOCK_LAUNCHD_UPDATER_LOADED="${MOCK_LAUNCHD_UPDATER_LOADED_UNDER_TEST:-false}"
        MOCK_LAUNCHD_UPDATER_DISABLED="${MOCK_LAUNCHD_UPDATER_DISABLED_UNDER_TEST:-false}"
        MOCK_LAUNCHD_STATE_DIR="$sandbox/launchd-state"
        ARC_INSTALL_MEMINFO_PATH="${ARC_INSTALL_MEMINFO_PATH_UNDER_TEST:-$sandbox/proc-meminfo}"
        ARC_HEALTH_TIMEOUT=4
        ARC_TEST_NODE_ARGS_LOG="$sandbox/node-args.log"
        ARC_TEST_SHARD_PREFLIGHT_LOG="$sandbox/preflight.log"
        ARC_TEST_AS_TARGET_LOG="$sandbox/as-target.log"
        TMPDIR="$sandbox/tmp"
        NO_COLOR=1
        LC_ALL=C
    )
    if [ -n "${ARC_WORKER_MODE_UNDER_TEST:-}" ]; then
        env_args+=(ARC_WORKER_MODE="$ARC_WORKER_MODE_UNDER_TEST")
    fi
    if [ "${ARC_COMPUTE_ENABLED_IS_SET_UNDER_TEST:-false}" = true ]; then
        env_args+=(ARC_COMPUTE_ENABLED="${ARC_COMPUTE_ENABLED_UNDER_TEST:-}")
    fi
    if [ -n "${GITHUB_TOKEN_UNDER_TEST:-}" ]; then
        env_args+=(GITHUB_TOKEN="$GITHUB_TOKEN_UNDER_TEST")
    fi
    if [ -n "${GH_TOKEN_UNDER_TEST:-}" ]; then
        env_args+=(GH_TOKEN="$GH_TOKEN_UNDER_TEST")
    fi
    if [ -n "${CURL_HOME_UNDER_TEST:-}" ]; then
        env_args+=(CURL_HOME="$CURL_HOME_UNDER_TEST")
    fi
    env -i "${env_args[@]}" /bin/bash "${INSTALLER_OVERRIDE_UNDER_TEST:-$INSTALLER}" "$@"
}

write_canonical_model() {
    printf 'ARC_MOCK_CANONICAL_SHARD_MODEL_V1\n' >"$1"
    chmod 600 "$1"
}

default_enrollment_cold_download_prepares_before_transaction_and_promotes_shard() {
    local sandbox managed_model marker_path output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
    marker_path="$sandbox/arc/$CANONICAL_MARKER_REL"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_ASSERT_SERVICE_UNTOUCHED_UNDER_TEST=true
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/cold-install.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    [ -f "$managed_model" ] && [ ! -L "$managed_model" ] || {
        printf 'cold install did not publish managed canonical model at %s\n' "$managed_model"
        return 1
    }
    [ ! -e "$sandbox/arc/$CANONICAL_PARTIAL_REL" ] || {
        printf 'cold install left partial model file behind after publication\n'
        return 1
    }
    assert_equals 600 "$(file_mode "$managed_model")" \
        'published user canonical model is not mode 0600' || return 1
    [ -f "$marker_path" ] && [ ! -L "$marker_path" ] || {
        printf 'cold install did not write managed canonical provenance marker\n'
        return 1
    }
    assert_file_contains "$marker_path" '^arc-chain-managed-canonical-model-v1$' \
        'managed canonical provenance marker header mismatch' || return 1
    assert_file_contains "$marker_path" "^path=$managed_model$" \
        'managed canonical provenance marker is not bound to exact model path' || return 1
    assert_equals '7' "$(wc -l < "$sandbox/arc/install.conf" | tr -d ' ')" \
        'install.conf broke its 7-line v1 schema' || return 1
    assert_file_contains "$sandbox/arc/install.conf" '^model_path=$' \
        'default auto-enrollment unexpectedly populated explicit model_path in install.conf' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^# ARC worker policy v2$' \
        'worker-policy.conf did not emit v2 schema' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^compute_enabled=true$' \
        'worker-policy.conf did not record compute_enabled=true' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'default eligible install did not promote to shard worker' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^model_source=auto$' \
        'default eligible install did not record model_source=auto' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=ready$' \
        'default eligible install did not record auto_model_status=ready' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" "^model_path=$managed_model$" \
        'worker-policy.conf did not bind published managed canonical model path' || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" '--community-shard-worker' \
        'runner did not configure --community-shard-worker' || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" "--model $managed_model" \
        'runner did not pass published canonical model path' || return 1
    assert_file_not_contains "$sandbox/arc/bin/run-arc-node" '--full-integer-worker|--community-mode' \
        'auto shard runner retained full-worker or observer flags' || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    : >"$sandbox/curl.log"
    : >"$sandbox/service.log"
    output="$sandbox/noop-update.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$output" 'Already up to date at v0\.8\.29' \
        'reconciled auto-shard install did not no-op on subsequent same-version update' || return 1
    assert_file_not_contains "$sandbox/curl.log" 'huggingface\.co|/releases/download/' \
        'reconciled auto-shard no-op downloaded model or release assets' || return 1
    assert_file_not_contains "$sandbox/service.log" 'restart arc-node\.service' \
        'reconciled auto-shard no-op restarted arc-node.service' || return 1
}

legacy_v1_and_absent_policy_auto_enroll_without_invented_opt_out() {
    local case_name sandbox key_before sentinel managed_model output
    for case_name in v1-policy absent-policy; do
        reset_auto_model_test_env
        new_sandbox
        sandbox="$NEW_SANDBOX"
        managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
        MOCK_HEALTH_PORT_UNDER_TEST=18444
        ARC_NODE_VERSION_UNDER_TEST=0.8.29
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --observer-only --user-service --port 18444 >"$sandbox/base-$case_name.out" 2>&1 || return 1
        key_before="$(file_sha256 "$sandbox/arc/identity/validator-key.json")"
        sentinel="$sandbox/arc/data/chain-sentinel"
        printf 'preserve-chain-state\n' >"$sentinel"

        if [ "$case_name" = v1-policy ]; then
            {
                printf '%s\n' '# ARC worker policy v1'
                printf 'policy_revision=arc-worker-policy-v1:legacy\n'
                printf 'installer_sha256=%s\n' "$(file_sha256 "$sandbox/arc/bin/arc-installer")"
                printf 'configured_worker_mode=auto\n'
                printf 'resolved_worker_mode=observer\n'
                printf 'model_path=\n'
            } >"$sandbox/arc/worker-policy.conf"
            chmod 600 "$sandbox/arc/worker-policy.conf"
        else
            rm -f "$sandbox/arc/worker-policy.conf"
        fi

        INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
        ARC_NODE_VERSION_UNDER_TEST=""
        MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
        MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
        MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
        MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
        MOCK_MODEL_ASSERT_SERVICE_UNTOUCHED_UNDER_TEST=true
        : >"$sandbox/service.log"
        output="$sandbox/promote-$case_name.out"
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --update-only >"$output" 2>&1 || {
                cat "$output"
                return 1
            }
        assert_file_contains "$output" 'Reconciling headless worker launcher policy at v0\.8\.29' \
            "$case_name did not trigger same-version policy reconciliation" || return 1
        assert_file_contains "$sandbox/arc/worker-policy.conf" '^compute_enabled=true$' \
            "$case_name invented an opt-out instead of enrolling automatically" || return 1
        assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
            "$case_name did not promote to shard worker" || return 1
        assert_file_contains "$sandbox/arc/worker-policy.conf" "^model_path=$managed_model$" \
            "$case_name did not publish managed canonical model" || return 1
        assert_equals "$key_before" "$(file_sha256 "$sandbox/arc/identity/validator-key.json")" \
            "$case_name altered validator identity" || return 1
        assert_file_contains "$sentinel" '^preserve-chain-state$' \
            "$case_name altered chain data" || return 1
    done
}

observer_only_persists_across_updates_and_enable_compute_preserves_explicit_model() {
    local sandbox custom_model output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --observer-only --user-service --port 18444 >"$sandbox/obs-init.out" 2>&1 || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^compute_enabled=false$' \
        '--observer-only did not persist compute_enabled=false' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=not_applicable$' \
        '--observer-only did not persist auto_model_status=not_applicable' || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" '--no-model-autodiscovery' \
        '--observer-only runner omitted --no-model-autodiscovery' || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.30.json" 0.8.30 \
        --update-only >"$sandbox/obs-upgrade.out" 2>&1 || {
            cat "$sandbox/obs-upgrade.out"
            return 1
        }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^compute_enabled=false$' \
        'upgrade lost persisted --observer-only preference' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
        'upgrade exited observer mode despite persisted --observer-only' || return 1

    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=ok
    output="$sandbox/obs-reenable.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.30.json" 0.8.30 \
        --update-only --enable-compute >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^compute_enabled=true$' \
        '--enable-compute did not re-enable compute' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        '--enable-compute did not promote back to shard worker' || return 1

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    custom_model="$sandbox/operator-custom.gguf"
    printf 'operator-selected-noncanonical-weights\n' >"$custom_model"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 --model "$custom_model" --worker-mode full >"$sandbox/exp-init.out" 2>&1 || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" "--model $custom_model --full-integer-worker" \
        'explicit full worker did not use operator model' || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only --observer-only >"$sandbox/exp-pause.out" 2>&1 || {
            cat "$sandbox/exp-pause.out"
            return 1
        }
    assert_file_contains "$sandbox/arc/bin/run-arc-node" '--no-model-autodiscovery' \
        'switching explicit worker to --observer-only did not invalidate worker launcher' || return 1
    assert_file_not_contains "$sandbox/arc/bin/run-arc-node" '--full-integer-worker|--model' \
        'switching explicit worker to --observer-only kept worker flags' || return 1
    assert_file_contains "$sandbox/arc/install.conf" "^model_path=$custom_model$" \
        '--observer-only erased saved explicit model_path from install.conf' || return 1

    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only --enable-compute >"$sandbox/exp-resume.out" 2>&1 || {
            cat "$sandbox/exp-resume.out"
            return 1
        }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^model_source=explicit$' \
        '--enable-compute did not restore explicit model_source' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=full$' \
        '--enable-compute did not restore configured full worker mode' || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" "--model $custom_model --full-integer-worker" \
        '--enable-compute did not restore saved operator --model selection' || return 1
}

reusable_caches_avoid_download_and_preserve_nonmatching_user_models() {
    local sandbox cached_path user_std user_canon user_std_sha user_canon_sha managed_model
    local cache_file

    for cache_file in ".arc/models/standard.gguf" ".arc-models/llama2-7b.gguf"; do
        reset_auto_model_test_env
        new_sandbox
        sandbox="$NEW_SANDBOX"
        cached_path="$sandbox/home/$cache_file"
        mkdir -p "$(dirname -- "$cached_path")"
        chmod 700 "$(dirname -- "$cached_path")"
        write_canonical_model "$cached_path"
        MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
        ARC_NODE_VERSION_UNDER_TEST=0.8.29
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --no-service --no-auto-update >"$sandbox/reuse.out" 2>&1 || {
                cat "$sandbox/reuse.out"
                return 1
            }
        assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
            "cached $cache_file did not promote to shard worker" || return 1
        assert_file_contains "$sandbox/arc/worker-policy.conf" "^model_path=$cached_path$" \
            "cached $cache_file was not reused in place" || return 1
        assert_file_not_contains "$sandbox/curl.log" 'huggingface\.co' \
            "cached $cache_file triggered a redundant download" || return 1
    done

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    mkdir -p "$sandbox/arc/models" "$sandbox/home/.arc-models"
    chmod 700 "$sandbox/arc" "$sandbox/arc/models" "$sandbox/home/.arc-models"
    printf 'arc-chain-managed-install-root-v1\npath=%s\n' "$sandbox/arc" >"$sandbox/arc/.arc-chain-install-root"
    chmod 600 "$sandbox/arc/.arc-chain-install-root"
    user_std="$sandbox/arc/models/standard.gguf"
    user_canon="$sandbox/arc/models/$CANONICAL_FILENAME"
    printf 'custom-user-standard-model\n' >"$user_std"
    printf 'custom-user-named-model\n' >"$user_canon"
    chmod 600 "$user_std" "$user_canon"
    user_std_sha="$(file_sha256 "$user_std")"
    user_canon_sha="$(file_sha256 "$user_canon")"
    write_canonical_model "$sandbox/foreign-owner.gguf"
    cp "$sandbox/foreign-owner.gguf" "$sandbox/home/.arc-models/llama2-7b.gguf"
    chmod 600 "$sandbox/home/.arc-models/llama2-7b.gguf"
    ln -s "$sandbox/foreign-owner.gguf" "$sandbox/home/.arc-models/standard.gguf"
    MOCK_MODEL_PATH_MATCH_UNDER_TEST="$sandbox/home/.arc-models/llama2-7b.gguf"
    MOCK_MODEL_PATH_UID_UNDER_TEST=99999
    managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$sandbox/nonmatching.out" 2>&1 || {
            cat "$sandbox/nonmatching.out"
            return 1
        }
    assert_equals "$user_std_sha" "$(file_sha256 "$user_std")" \
        'installer modified nonmatching user standard.gguf' || return 1
    assert_equals "$user_canon_sha" "$(file_sha256 "$user_canon")" \
        'installer modified nonmatching user llama-2-7b-chat.Q4_K_M.gguf' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" "^model_path=$managed_model$" \
        'installer did not isolate managed canonical download from nonmatching/foreign/symlink caches' || return 1
    assert_file_contains "$sandbox/curl.log" 'huggingface\.co' \
        'installer wrongly trusted symlink or foreign-owned cached model' || return 1
}

corrupt_managed_cache_quarantines_and_recovers_while_unmarked_refuses() {
    local sandbox managed_model quarantine_path marker_path unmarked_sha output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
    quarantine_path="$sandbox/arc/$CANONICAL_QUARANTINE_REL"
    marker_path="$sandbox/arc/$CANONICAL_MARKER_REL"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 >"$sandbox/corrupt-init.out" 2>&1 || return 1
    [ -f "$marker_path" ] || {
        printf 'initial auto install missing provenance marker\n'
        return 1
    }

    printf 'ARC_MOCK_MODEL_WRONG_SIZE_BYTES=4096\n' >"$managed_model"
    chmod 600 "$managed_model"
    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
    output="$sandbox/corrupt-recover.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$output" 'Quarantined corrupt installer-managed canonical model' \
        'corrupt managed cache did not log quarantine and recovery' || return 1
    assert_file_contains "$managed_model" '^ARC_MOCK_CANONICAL_SHARD_MODEL_V1$' \
        'corrupt managed cache was not restored with verified canonical model' || return 1
    [ ! -e "$quarantine_path" ] || {
        printf 'stale corrupt quarantine was not cleaned after verified republication\n'
        return 1
    }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'recovered managed cache did not stay in shard worker mode' || return 1

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
    mkdir -p "$(dirname -- "$managed_model")"
    chmod 700 "$sandbox/arc" "$sandbox/arc/models" "$(dirname -- "$managed_model")"
    printf 'arc-chain-managed-install-root-v1\npath=%s\n' "$sandbox/arc" >"$sandbox/arc/.arc-chain-install-root"
    chmod 600 "$sandbox/arc/.arc-chain-install-root"
    printf 'unmarked-user-planted-file\n' >"$managed_model"
    chmod 600 "$managed_model"
    unmarked_sha="$(file_sha256 "$managed_model")"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/unmarked-refuse.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_equals "$unmarked_sha" "$(file_sha256 "$managed_model")" \
        'installer modified or quarantined an unmarked file without provenance' || return 1
    assert_file_not_contains "$sandbox/curl.log" 'huggingface\.co' \
        'unmarked destination refusal still attempted a model download' || return 1
    assert_file_contains "$output" 'refusing to overwrite without managed cache provenance' \
        'unmarked destination refusal did not explain missing provenance' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
        'unmarked destination refusal did not stay in guarded observer mode' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=pending$' \
        'unmarked destination refusal did not record auto_model_status=pending' || return 1
}

resumable_download_handles_stall_range_rejection_and_cross_run_retry() {
    local sandbox partial_path managed_model output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=stall-then-resume
    MOCK_MODEL_DOWNLOAD_STATE_DIR_UNDER_TEST="$sandbox/dl-state-1"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/stall-resume.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_equals '2' "$(sed -n '1p' "$sandbox/dl-state-1/attempts")" \
        'stall-then-resume did not complete on second resumed attempt' || return 1
    assert_file_contains "$sandbox/model-curl-env.log" 'resume=-$' \
        'resumed attempt did not pass -C - to curl' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'stall-then-resume did not promote to shard' || return 1

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    partial_path="$sandbox/arc/$CANONICAL_PARTIAL_REL"
    mkdir -p "$(dirname -- "$partial_path")"
    chmod 700 "$sandbox/arc" "$sandbox/arc/models" "$(dirname -- "$partial_path")"
    printf 'arc-chain-managed-install-root-v1\npath=%s\n' "$sandbox/arc" >"$sandbox/arc/.arc-chain-install-root"
    chmod 600 "$sandbox/arc/.arc-chain-install-root"
    printf 'ARC_MOCK_MODEL_PARTIAL_BYTES=1073741824\n' >"$partial_path"
    chmod 600 "$partial_path"
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=range-rejected-then-ok
    MOCK_MODEL_DOWNLOAD_STATE_DIR_UNDER_TEST="$sandbox/dl-state-416"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/range-416.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$output" 'rejected byte-range resume; restarting clean download' \
        'HTTP 416 / curl exit 33 did not trigger clean restart' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'clean restart after range rejection did not promote to shard' || return 1

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    partial_path="$sandbox/arc/$CANONICAL_PARTIAL_REL"
    managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=stall-always
    MOCK_MODEL_DOWNLOAD_STATE_DIR_UNDER_TEST="$sandbox/dl-state-cross"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/cross-run-1.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_equals '4' "$(sed -n '1p' "$sandbox/dl-state-cross/attempts")" \
        'bounded download retry loop did not cap at 4 attempts' || return 1
    [ -f "$partial_path" ] && [ ! -e "$managed_model" ] || {
        printf 'stalled first run did not preserve valid partial without publishing\n'
        return 1
    }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
        'stalled fresh install did not stay guarded observer' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=pending$' \
        'stalled fresh install did not mark auto_model_status=pending' || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=resume-only
    output="$sandbox/cross-run-2.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    [ -f "$managed_model" ] && [ ! -e "$partial_path" ] || {
        printf 'second run did not resume partial into published canonical model\n'
        return 1
    }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'second run did not promote to shard worker' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=ready$' \
        'second run did not mark auto_model_status=ready' || return 1
}

corrupt_size_hash_and_low_disk_with_partial_margin_enforcement() {
    local mode sandbox managed_model partial_path output
    for mode in wrong-size-small wrong-size-large wrong-hash; do
        reset_auto_model_test_env
        new_sandbox
        sandbox="$NEW_SANDBOX"
        managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
        partial_path="$sandbox/arc/$CANONICAL_PARTIAL_REL"
        MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST="$mode"
        ARC_NODE_VERSION_UNDER_TEST=0.8.29
        output="$sandbox/bad-$mode.out"
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --no-service --no-auto-update >"$output" 2>&1 || {
                cat "$output"
                return 1
            }
        [ ! -e "$managed_model" ] && [ ! -e "$partial_path" ] || {
            printf '%s left published model or invalid partial behind\n' "$mode"
            return 1
        }
        assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
            "$mode did not remain guarded observer" || return 1
        assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=pending$' \
            "$mode did not stay retryable pending" || return 1
        assert_file_not_contains "$sandbox/arc/bin/run-arc-node" '--full-integer-worker|--community-shard-worker' \
            "$mode enabled worker flags after failed verification" || return 1
    done

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    MOCK_DF_AVAIL_KIB_UNDER_TEST=4194304
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/low-disk.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$output" 'insufficient free disk space' \
        'low disk did not report insufficient free disk space' || return 1
    assert_file_not_contains "$sandbox/curl.log" 'huggingface\.co' \
        'low disk attempted model download before rejecting' || return 1

    partial_path="$sandbox/arc/$CANONICAL_PARTIAL_REL"
    printf 'ARC_MOCK_MODEL_PARTIAL_BYTES=2147483648\n' >"$partial_path"
    chmod 600 "$partial_path"
    MOCK_DF_AVAIL_KIB_UNDER_TEST=2621440
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=resume-only
    output="$sandbox/partial-disk-ok.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'partial-adjusted 512 MiB disk margin did not allow valid resume to succeed' || return 1
}

low_ram_defers_without_download_and_no_auto_full_fallback_on_admission_failure() {
    local sandbox managed_model output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    printf 'MemTotal:        8388608 kB\nMemAvailable:    6291456 kB\n' >"$sandbox/low-ram-meminfo"
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/low-ram-meminfo"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 >"$sandbox/low-ram-init.out" 2>&1 || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
        '8 GB host did not defer to guarded observer' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^auto_model_status=pending$' \
        '8 GB host did not persist auto_model_status=pending' || return 1
    assert_file_not_contains "$sandbox/curl.log" 'huggingface\.co' \
        '8 GB host downloaded 4 GB model despite insufficient RAM' || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true
    : >"$sandbox/curl.log"
    : >"$sandbox/service.log"
    output="$sandbox/low-ram-noop.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$output" 2>&1 || return 1
    assert_file_contains "$output" 'Automatic compute remains deferred' \
        'low-RAM same-version no-op did not log deferral reason' || return 1
    assert_file_contains "$output" 'Already up to date at v0\.8\.29' \
        'low-RAM same-version update did not no-op' || return 1
    assert_file_not_contains "$sandbox/curl.log" 'huggingface\.co|/releases/download/' \
        'low-RAM same-version no-op downloaded assets' || return 1

    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/proc-meminfo"
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=ok
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$sandbox/ram-recovered.out" 2>&1 || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'upgraded 16 GB host did not promote pending observer to shard' || return 1

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    managed_model="$sandbox/arc/$CANONICAL_CACHE_REL"
    MOCK_SHARD_ADMITTED_LAYERS_UNDER_TEST=5
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/admit-5-layers.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || return 1
    assert_file_contains "$output" 'refusing full-model fallback for auto-provisioned canonical model' \
        'admission failure did not explicitly refuse full-model fallback' || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
        'admission failure did not remain guarded observer' || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" '--no-model-autodiscovery' \
        'admission failure omitted --no-model-autodiscovery guard' || return 1
    assert_file_not_contains "$sandbox/arc/bin/run-arc-node" '--full-integer-worker' \
        'auto-provisioned model silently fell back to --full-integer-worker' || return 1
    [ -f "$managed_model" ] || {
        printf 'verified canonical model was not preserved for retry after admission failure\n'
        return 1
    }

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    cp "$sandbox/proc-meminfo" "$sandbox/dynamic-meminfo"
    printf 'MemTotal:       16777216 kB\nMemAvailable:    2097152 kB\n' >"$sandbox/pressured-meminfo"
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/dynamic-meminfo"
    MOCK_MODEL_POST_DOWNLOAD_MEMINFO_SOURCE_UNDER_TEST="$sandbox/pressured-meminfo"
    MOCK_MODEL_POST_DOWNLOAD_MEMINFO_TARGET_UNDER_TEST="$sandbox/dynamic-meminfo"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/post-dl-pressure.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || return 1
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=observer$' \
        'post-download memory pressure did not re-check fresh memory and stay observer' || return 1
    assert_file_not_contains "$sandbox/arc/bin/run-arc-node" '--full-integer-worker' \
        'post-download memory pressure silently fell back to full-integer-worker' || return 1
}

credential_isolation_curl_disable_and_https_only_for_model_origin() {
    local sandbox hf_line output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    mkdir -p "$sandbox/hostile-curlrc"
    printf 'header = "Authorization: Bearer leaked-from-curlrc"\n' >"$sandbox/hostile-curlrc/.curlrc"
    GITHUB_TOKEN_UNDER_TEST=ghp_test_release_token_12345
    GH_TOKEN_UNDER_TEST=ghp_test_gh_token_67890
    CURL_HOME_UNDER_TEST="$sandbox/hostile-curlrc"
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    output="$sandbox/cred-isolation.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --no-service --no-auto-update >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$sandbox/curl.log" 'Authorization: Bearer ghp_test_release_token_12345.*api\.github\.com' \
        'GitHub release fetch lost authenticated GITHUB_TOKEN header' || return 1
    assert_file_contains "$sandbox/model-curl-env.log" '^first_arg=--disable;curl_home=UNSET;github_token=UNSET;gh_token=UNSET;auth_header=false;' \
        'model download leaked curlrc/CURL_HOME/GITHUB_TOKEN/GH_TOKEN or Authorization header' || return 1
    hf_line="$(grep -F "$CANONICAL_MODEL_URL" "$sandbox/curl.log" | head -n 1)"
    [ -n "$hf_line" ] || {
        printf 'curl.log missing pinned canonical model URL\n'
        return 1
    }
    case "$hf_line" in
        '--disable '*) ;;
        *)
            printf 'model curl did not pass --disable as first option: %s\n' "$hf_line"
            return 1 ;;
    esac
    printf '%s\n' "$hf_line" >"$sandbox/hf-line.log"
    assert_file_contains "$sandbox/hf-line.log" '--proto =https --proto-redir =https --tlsv1\.2' \
        'model download omitted strict HTTPS-only curl flags' || return 1
    assert_file_contains "$sandbox/hf-line.log" '--max-filesize 4081004224' \
        'model download omitted exact --max-filesize bound' || return 1
    assert_file_not_contains "$sandbox/hf-line.log" 'Authorization|ghp_test_release_token_12345|ghp_test_gh_token_67890' \
        'model download command line contained GitHub credentials' || return 1
}

failed_retry_preserves_running_observer_and_health_rollback_restores_observer() {
    local sandbox key_before runner_before policy_before sentinel fail_mode status output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    printf 'MemTotal:        8388608 kB\nMemAvailable:    6291456 kB\n' >"$sandbox/low-ram-meminfo"
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/low-ram-meminfo"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 >"$sandbox/obs-base.out" 2>&1 || return 1

    sentinel="$sandbox/arc/data/existing-chain-state"
    printf 'healthy-observer-chain-data\n' >"$sentinel"
    key_before="$(file_sha256 "$sandbox/arc/identity/validator-key.json")"
    runner_before="$(file_sha256 "$sandbox/arc/bin/run-arc-node")"
    policy_before="$(file_sha256 "$sandbox/arc/worker-policy.conf")"

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/proc-meminfo"
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=true
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=true

    for fail_mode in fail-connect wrong-hash; do
        : >"$sandbox/service.log"
        MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST="$fail_mode"
        output="$sandbox/retry-$fail_mode.out"
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --update-only >"$output" 2>&1
        status=$?
        [ "$status" -ne 0 ] || {
            printf 'same-version retry %s silently returned exit 0\n' "$fail_mode"
            return 1
        }
        assert_file_contains "$output" 'existing guarded observer service was left untouched' \
            "retry $fail_mode did not report preserving running observer" || return 1
        assert_file_not_contains "$sandbox/service.log" '^systemctl( --user)? (stop|restart|disable|enable|start) ' \
            "retry $fail_mode mutated the healthy running observer service" || return 1
        assert_equals "$key_before" "$(file_sha256 "$sandbox/arc/identity/validator-key.json")" \
            "retry $fail_mode mutated validator identity" || return 1
        assert_equals "$runner_before" "$(file_sha256 "$sandbox/arc/bin/run-arc-node")" \
            "retry $fail_mode mutated run-arc-node" || return 1
        assert_equals "$policy_before" "$(file_sha256 "$sandbox/arc/worker-policy.conf")" \
            "retry $fail_mode mutated worker-policy.conf" || return 1
        assert_file_contains "$sentinel" '^healthy-observer-chain-data$' \
            "retry $fail_mode mutated chain data" || return 1
    done

    : >"$sandbox/service.log"
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=ok
    MOCK_HEALTH_STATUS_UNDER_TEST=starting
    output="$sandbox/promotion-health-rb.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$output" 2>&1
    status=$?
    [ "$status" -ne 0 ] || {
        printf 'unhealthy shard promotion unexpectedly committed\n'
        return 1
    }
    assert_file_contains "$output" 'Previous ARC installation and service state restored' \
        'unhealthy shard promotion did not roll back cleanly' || return 1
    assert_equals "$runner_before" "$(file_sha256 "$sandbox/arc/bin/run-arc-node")" \
        'health rollback did not restore observer run-arc-node' || return 1
    assert_equals "$policy_before" "$(file_sha256 "$sandbox/arc/worker-policy.conf")" \
        'health rollback did not restore observer worker-policy.conf' || return 1
    assert_equals "$key_before" "$(file_sha256 "$sandbox/arc/identity/validator-key.json")" \
        'health rollback altered validator identity' || return 1
}

stopped_and_disabled_services_stage_auto_promotion_without_starting() {
    local sandbox output
    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    printf 'MemTotal:        8388608 kB\nMemAvailable:    6291456 kB\n' >"$sandbox/low-ram-meminfo"
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/low-ram-meminfo"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --user-service --port 18444 >"$sandbox/sd-stopped-init.out" 2>&1 || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    ARC_INSTALL_MEMINFO_PATH_UNDER_TEST="$sandbox/proc-meminfo"
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=ok
    MOCK_SYSTEMD_NODE_ACTIVE_UNDER_TEST=false
    MOCK_SYSTEMD_NODE_ENABLED_UNDER_TEST=false
    MOCK_SYSTEMD_UPDATER_ACTIVE_UNDER_TEST=false
    MOCK_SYSTEMD_UPDATER_ENABLED_UNDER_TEST=false
    printf 'false\n' >"$sandbox/systemd-state/arc-node.service.active"
    printf 'false\n' >"$sandbox/systemd-state/arc-node.service.enabled"
    printf 'false\n' >"$sandbox/systemd-state/arc-node-update.timer.active"
    printf 'false\n' >"$sandbox/systemd-state/arc-node-update.timer.enabled"
    MOCK_HEALTH_STATUS_UNDER_TEST=unreachable
    : >"$sandbox/service.log"
    output="$sandbox/sd-stopped-promote.out"
    invoke_auto_installer "$sandbox" Linux x86_64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'stopped systemd service did not stage auto-shard promotion' || return 1
    assert_file_contains "$sandbox/arc/bin/run-arc-node" '--community-shard-worker' \
        'stopped systemd service did not stage shard runner' || return 1
    assert_file_not_contains "$sandbox/service.log" 'systemctl --user (enable|start|restart) arc-node\.service' \
        'auto-shard promotion started or enabled a manually stopped systemd service' || return 1
    assert_file_contains "$output" 'staged stopped/disabled; not started or serving inference' \
        'staged-stopped auto-shard promotion omitted truthful summary' || return 1

    reset_auto_model_test_env
    new_sandbox
    sandbox="$NEW_SANDBOX"
    MOCK_HEALTH_PORT_UNDER_TEST=18444
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
    ARC_NODE_VERSION_UNDER_TEST=0.8.29
    invoke_auto_installer "$sandbox" Darwin arm64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --observer-only --port 18444 >"$sandbox/ld-stopped-init.out" 2>&1 || return 1

    INSTALLER_OVERRIDE_UNDER_TEST="$sandbox/arc/bin/arc-installer"
    ARC_NODE_VERSION_UNDER_TEST=""
    MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=ok
    MOCK_LAUNCHD_NODE_LOADED_UNDER_TEST=false
    MOCK_LAUNCHD_NODE_DISABLED_UNDER_TEST=true
    MOCK_LAUNCHD_UPDATER_LOADED_UNDER_TEST=false
    MOCK_LAUNCHD_UPDATER_DISABLED_UNDER_TEST=true
    printf 'false\n' >"$sandbox/launchd-state/network.arc.node.loaded"
    printf 'false\n' >"$sandbox/launchd-state/network.arc.update.loaded"
    MOCK_HEALTH_STATUS_UNDER_TEST=unreachable
    : >"$sandbox/service.log"
    output="$sandbox/ld-stopped-enable.out"
    invoke_auto_installer "$sandbox" Darwin arm64 \
        "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
        --update-only --enable-compute >"$output" 2>&1 || {
            cat "$output"
            return 1
        }
    assert_file_contains "$sandbox/arc/worker-policy.conf" '^resolved_worker_mode=shard$' \
        'disabled launchd service did not stage auto-shard promotion' || return 1
    assert_file_not_contains "$sandbox/service.log" '^launchctl (enable|bootstrap|kickstart) ' \
        'auto-shard promotion enabled, bootstrapped, or kickstarted disabled launchd service' || return 1
}

strict_boolean_and_v2_policy_malformed_inputs_fail_before_network() {
    local bad_bool sandbox status case_name output
    for bad_bool in '1' '0' 'yes' 'no' 'TRUE' 'FALSE' ''; do
        reset_auto_model_test_env
        new_sandbox
        sandbox="$NEW_SANDBOX"
        ARC_COMPUTE_ENABLED_IS_SET_UNDER_TEST=true
        ARC_COMPUTE_ENABLED_UNDER_TEST="$bad_bool"
        output="$sandbox/bad-bool.out"
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --no-service --no-auto-update >"$output" 2>&1
        status=$?
        [ "$status" -ne 0 ] || {
            printf 'installer accepted non-strict ARC_COMPUTE_ENABLED=%q\n' "$bad_bool"
            return 1
        }
        [ ! -s "$sandbox/curl.log" ] || {
            printf 'malformed ARC_COMPUTE_ENABLED=%q reached network\n' "$bad_bool"
            return 1
        }
    done

    for case_name in both-flags obs-with-model obs-with-shard; do
        reset_auto_model_test_env
        new_sandbox
        sandbox="$NEW_SANDBOX"
        write_canonical_model "$sandbox/explicit.gguf"
        case "$case_name" in
            both-flags)
                invoke_auto_installer "$sandbox" Linux x86_64 \
                    "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
                    --no-service --observer-only --enable-compute >"$sandbox/flag-$case_name.out" 2>&1 ;;
            obs-with-model)
                invoke_auto_installer "$sandbox" Linux x86_64 \
                    "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
                    --no-service --observer-only --model "$sandbox/explicit.gguf" >"$sandbox/flag-$case_name.out" 2>&1 ;;
            obs-with-shard)
                invoke_auto_installer "$sandbox" Linux x86_64 \
                    "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
                    --no-service --observer-only --worker-mode shard >"$sandbox/flag-$case_name.out" 2>&1 ;;
        esac
        status=$?
        [ "$status" -ne 0 ] && [ ! -s "$sandbox/curl.log" ] || {
            printf 'conflicting CLI option case %s succeeded or hit network\n' "$case_name"
            return 1
        }
    done

    for case_name in bad-bool-yes bad-bool-one disabled-shard full-auto observer-ready v1-with-v2-key; do
        reset_auto_model_test_env
        new_sandbox
        sandbox="$NEW_SANDBOX"
        MOCK_MODEL_DOWNLOAD_MODE_UNDER_TEST=fail-if-called
        ARC_NODE_VERSION_UNDER_TEST=0.8.29
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --observer-only --no-service --no-auto-update >"$sandbox/pol-base.out" 2>&1 || return 1
        : >"$sandbox/curl.log"
        case "$case_name" in
            bad-bool-yes)
                sed -i.bak 's/^compute_enabled=.*/compute_enabled=yes/' "$sandbox/arc/worker-policy.conf" ;;
            bad-bool-one)
                sed -i.bak 's/^compute_enabled=.*/compute_enabled=1/' "$sandbox/arc/worker-policy.conf" ;;
            disabled-shard)
                sed -i.bak 's/^resolved_worker_mode=.*/resolved_worker_mode=shard/' "$sandbox/arc/worker-policy.conf" ;;
            full-auto)
                printf '%s\n' \
                    '# ARC worker policy v2' \
                    'policy_revision=arc-worker-policy-v2:test' \
                    'installer_sha256=stdin-unpinned' \
                    'compute_enabled=true' \
                    'configured_worker_mode=auto' \
                    'resolved_worker_mode=full' \
                    'model_source=auto' \
                    'auto_model_status=ready' \
                    "model_path=$sandbox/arc/$CANONICAL_CACHE_REL" >"$sandbox/arc/worker-policy.conf" ;;
            observer-ready)
                printf '%s\n' \
                    '# ARC worker policy v2' \
                    'policy_revision=arc-worker-policy-v2:test' \
                    'installer_sha256=stdin-unpinned' \
                    'compute_enabled=true' \
                    'configured_worker_mode=auto' \
                    'resolved_worker_mode=observer' \
                    'model_source=none' \
                    'auto_model_status=ready' \
                    'model_path=' >"$sandbox/arc/worker-policy.conf" ;;
            v1-with-v2-key)
                printf '%s\n' \
                    '# ARC worker policy v1' \
                    'policy_revision=arc-worker-policy-v1:test' \
                    'installer_sha256=stdin-unpinned' \
                    'compute_enabled=true' \
                    'configured_worker_mode=auto' \
                    'resolved_worker_mode=observer' \
                    'model_path=' >"$sandbox/arc/worker-policy.conf" ;;
        esac
        rm -f "$sandbox/arc/worker-policy.conf.bak"
        chmod 600 "$sandbox/arc/worker-policy.conf"
        invoke_auto_installer "$sandbox" Linux x86_64 \
            "$TEST_DIR/fixtures/release-v0.8.29.json" 0.8.29 \
            --no-service --update-only >"$sandbox/pol-reject-$case_name.out" 2>&1
        status=$?
        [ "$status" -ne 0 ] && [ ! -s "$sandbox/curl.log" ] || {
            printf 'malformed worker-policy.conf case %s succeeded or hit network\n' "$case_name"
            return 1
        }
    done
}

run_test 'default enrollment cold download prepares verified canonical model before transaction and promotes shard' default_enrollment_cold_download_prepares_before_transaction_and_promotes_shard
run_test 'legacy v1 and absent worker-policy.conf auto-enroll without inventing opt-out provenance' legacy_v1_and_absent_policy_auto_enroll_without_invented_opt_out
run_test '--observer-only persists across updates and --enable-compute preserves saved explicit --model' observer_only_persists_across_updates_and_enable_compute_preserves_explicit_model
run_test 'reusable verified caches avoid download while nonmatching, foreign, and symlinked models stay untouched' reusable_caches_avoid_download_and_preserve_nonmatching_user_models
run_test 'corrupt proven-managed cache quarantines and recovers while unmarked paths fail closed' corrupt_managed_cache_quarantines_and_recovers_while_unmarked_refuses
run_test 'bounded resumable download handles mid-run stall, HTTP 416 reset, and cross-run --update-only resume' resumable_download_handles_stall_range_rejection_and_cross_run_retry
run_test 'wrong-size, wrong-hash, and low-disk checks reject unverified bytes and enforce partial-adjusted 512 MiB margin' corrupt_size_hash_and_low_disk_with_partial_margin_enforcement
run_test 'low-RAM defers without download and post-download admission/memory failures never fall back to full worker' low_ram_defers_without_download_and_no_auto_full_fallback_on_admission_failure
run_test 'model download passes --disable first, strips curlrc and GitHub tokens, enforces HTTPS, and keeps GitHub auth' credential_isolation_curl_disable_and_https_only_for_model_origin
run_test 'failed same-version retry preserves running observer untouched and health failure rolls back cleanly' failed_retry_preserves_running_observer_and_health_rollback_restores_observer
run_test 'manually stopped systemd and disabled launchd services stage auto-promotion without starting' stopped_and_disabled_services_stage_auto_promotion_without_starting
run_test 'malformed boolean env vars, conflicting flags, and inconsistent v2 worker-policy.conf fail closed before network' strict_boolean_and_v2_policy_malformed_inputs_fail_before_network

finish_tests
