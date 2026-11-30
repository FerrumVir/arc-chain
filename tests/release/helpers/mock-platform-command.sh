#!/usr/bin/env bash
set -u

command_name="$(basename "$0")"
case "$command_name" in
    uname)
        case "${1:-}" in
            -s) printf '%s\n' "${TEST_UNAME_S:?TEST_UNAME_S is required}" ;;
            -m) printf '%s\n' "${TEST_UNAME_M:?TEST_UNAME_M is required}" ;;
            *)  printf '%s\n' "${TEST_UNAME_S:?TEST_UNAME_S is required}" ;;
        esac
        ;;
    sleep)
        if [ "${MOCK_REAL_SLEEP:-false}" = true ]; then
            /bin/sleep 0.05
        fi
        exit 0
        ;;
    free)
        printf '              total        used        free\n'
        printf 'Mem:             16           1          15\n'
        ;;
    df)
        if [ "${MOCK_DF_FAIL:-false}" = true ]; then
            exit 1
        fi
        if [ -n "${MOCK_ROOT_ONLY_MODEL_PREFIX:-}" ] \
            && [ "${MOCK_CURRENT_UID:-1000}" -ne 0 ] \
            && [ "${MOCK_EXECUTING_AS_ROOT:-false}" != true ]; then
            for df_arg in "$@"; do
                case "$df_arg" in
                    "${MOCK_ROOT_ONLY_MODEL_PREFIX}/"*)
                        printf 'df: %s: Permission denied\n' "$df_arg" >&2
                        exit 1
                        ;;
                esac
            done
        fi
        df_avail_kib="${MOCK_DF_AVAIL_KIB:-20971520}"
        if [ -n "${MOCK_DF_RECLAIM_WHEN_ABSENT_PATH:-}" ] \
            && [ ! -e "$MOCK_DF_RECLAIM_WHEN_ABSENT_PATH" ] \
            && [ ! -L "$MOCK_DF_RECLAIM_WHEN_ABSENT_PATH" ]; then
            df_avail_kib="${MOCK_DF_AVAIL_KIB_AFTER_RECLAIM:-$df_avail_kib}"
        fi
        printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\n'
        printf 'mockfs 104857600 1048576 %s 1%% /\n' "$df_avail_kib"
        ;;
    cmp)
        if [ -n "${MOCK_ROOT_ONLY_MODEL_PREFIX:-}" ] \
            && [ "${MOCK_CURRENT_UID:-1000}" -ne 0 ] \
            && [ "${MOCK_EXECUTING_AS_ROOT:-false}" != true ]; then
            for cmp_arg in "$@"; do
                case "$cmp_arg" in
                    "${MOCK_ROOT_ONLY_MODEL_PREFIX}/"*)
                        printf 'cmp: %s: Permission denied\n' "$cmp_arg" >&2
                        exit 2
                        ;;
                esac
            done
        fi
        if [ -x /usr/bin/cmp ]; then
            exec /usr/bin/cmp "$@"
        elif [ -x /bin/cmp ]; then
            exec /bin/cmp "$@"
        else
            exit 127
        fi
        ;;
    sha256sum)
        if [ -n "${MOCK_SHA256_LOG:-}" ]; then
            printf 'as_root=%s uid=%s args=%s\n' \
                "${MOCK_EXECUTING_AS_ROOT:-false}" \
                "${MOCK_CURRENT_UID:-1000}" \
                "$*" >>"$MOCK_SHA256_LOG"
        fi
        if [ -n "${MOCK_ROOT_ONLY_MODEL_PREFIX:-}" ] \
            && [ "${MOCK_CURRENT_UID:-1000}" -ne 0 ] \
            && [ "${MOCK_EXECUTING_AS_ROOT:-false}" != true ]; then
            case "${1:-}" in
                "${MOCK_ROOT_ONLY_MODEL_PREFIX}/"*)
                    printf 'sha256sum: %s: Permission denied\n' "$1" >&2
                    exit 1
                    ;;
            esac
        fi
        if [ "${MOCK_ROOT_ONLY_PARTIAL_READ:-false}" = true ] \
            && [ "${MOCK_CURRENT_UID:-1000}" -ne 0 ] \
            && [ "${MOCK_EXECUTING_AS_ROOT:-false}" != true ]; then
            case "${1:-}" in
                *.part)
                    printf 'sha256sum: %s: Permission denied\n' "$1" >&2
                    exit 1
                    ;;
            esac
        fi
        if [ -n "${MOCK_SHA256_FAIL_ONCE_PATH:-}" ] \
            && [ "${1:-}" = "$MOCK_SHA256_FAIL_ONCE_PATH" ]; then
            sha_fail_marker="${MOCK_SHA256_FAIL_ONCE_FILE:?MOCK_SHA256_FAIL_ONCE_FILE is required when sha256 failure injection is active}"
            if [ ! -e "$sha_fail_marker" ]; then
                : >"$sha_fail_marker"
                printf 'sha256sum: %s: Input/output error\n' "$1" >&2
                exit 1
            fi
        fi
        if [ "${MOCK_TINY_CANONICAL_MODEL:-false}" = true ] \
            && [ "$#" -eq 1 ] && [ -f "$1" ] && [ ! -L "$1" ]; then
            tiny_header="$(sed -n '1p' "$1" 2>/dev/null || true)"
            case "$tiny_header" in
                ARC_MOCK_CANONICAL_SHARD_MODEL_V1)
                    printf '08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa  %s\n' "$1"
                    exit 0
                    ;;
                ARC_MOCK_MODEL_WRONG_HASH_V1)
                    printf 'ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff  %s\n' "$1"
                    exit 0
                    ;;
            esac
        fi
        if [ -x /usr/bin/sha256sum ]; then
            /usr/bin/sha256sum "$@"
        elif [ -x /bin/sha256sum ]; then
            /bin/sha256sum "$@"
        elif [ -x /usr/bin/shasum ]; then
            /usr/bin/shasum -a 256 "$@"
        else
            exit 127
        fi
        ;;
    sysctl)
        printf '%s\n' "${MOCK_SYSCTL_MEMSIZE:-17179869184}"
        ;;
    vm_stat)
        printf 'Mach Virtual Memory Statistics: (page size of %s bytes)\n' "${MOCK_VM_STAT_PAGE_SIZE:-4096}"
        printf 'Pages free:                             %s.\n' "${MOCK_VM_STAT_FREE_PAGES:-3145728}"
        printf 'Pages active:                           %s.\n' "${MOCK_VM_STAT_ACTIVE_PAGES:-262144}"
        printf 'Pages inactive:                         %s.\n' "${MOCK_VM_STAT_INACTIVE_PAGES:-0}"
        printf 'Pages speculative:                      %s.\n' "${MOCK_VM_STAT_SPECULATIVE_PAGES:-0}"
        printf 'Pages purgeable:                        %s.\n' "${MOCK_VM_STAT_PURGEABLE_PAGES:-0}"
        ;;
    openssl)
        if [ "${1:-}" = rand ]; then
            printf '01020304\n'
        else
            exit 2
        fi
        ;;
    ssh-keygen)
        case " $* " in
            *' -Y verify '*)
                signature_file=''
                while [ "$#" -gt 0 ]; do
                    if [ "$1" = -s ] && [ "$#" -gt 1 ]; then
                        signature_file="$2"
                        break
                    fi
                    shift
                done
                [ -n "$signature_file" ] \
                    && grep -Fxq 'ARC TEST RELEASE SIGNATURE v1' "$signature_file"
                ;;
            *) exit 2 ;;
        esac
        ;;
    hostname)
        printf 'arc-contract-test\n'
        ;;
    id)
        current_uid="${MOCK_CURRENT_UID:-1000}"
        current_user="${MOCK_CURRENT_USER:-arc-community-test}"
        target_user="${MOCK_TARGET_USER:-arc-community-test}"
        target_uid="${MOCK_TARGET_UID:-1000}"
        target_group="${MOCK_TARGET_GROUP:-arc-community-test}"
        case "${1:-}" in
            -u)
                if [ "$#" -gt 1 ]; then printf '%s\n' "$target_uid"; else printf '%s\n' "$current_uid"; fi ;;
            -un) printf '%s\n' "$current_user" ;;
            -gn) printf '%s\n' "$target_group" ;;
            '')  printf 'uid=%s(%s) gid=%s(%s)\n' "$current_uid" "$current_user" "$target_uid" "$target_group" ;;
            "$current_user"|"$target_user") exit 0 ;;
            *) exit 1 ;;
        esac
        ;;
    getent)
        if [ "${1:-}" = passwd ] && [ "${2:-}" = "${MOCK_TARGET_USER:-arc-community-test}" ]; then
            printf '%s:x:%s:%s:ARC test user:%s:/bin/bash\n' \
                "${MOCK_TARGET_USER:-arc-community-test}" \
                "${MOCK_TARGET_UID:-1000}" \
                "${MOCK_TARGET_UID:-1000}" \
                "${MOCK_TARGET_HOME:?MOCK_TARGET_HOME is required}"
        else
            exit 2
        fi
        ;;
    chown)
        printf 'chown %s\n' "$*" >>"${MOCK_OWNER_LOG:?MOCK_OWNER_LOG is required}"
        exit 0
        ;;
    stat)
        last_argument="${!#}"
        if [ -n "${MOCK_ROOT_ONLY_MODEL_PREFIX:-}" ] \
            && [ "${MOCK_CURRENT_UID:-1000}" -ne 0 ] \
            && [ "${MOCK_EXECUTING_AS_ROOT:-false}" != true ]; then
            case "$last_argument" in
                "${MOCK_ROOT_ONLY_MODEL_PREFIX}/"*)
                    printf 'stat: cannot stat %s: Permission denied\n' "$last_argument" >&2
                    exit 1
                    ;;
            esac
        fi
        if [ -n "${MOCK_MODEL_PATH_MATCH:-}" ] \
            && [ "$last_argument" = "$MOCK_MODEL_PATH_MATCH" ]; then
            case " $* " in
                *' %u '*)
                    printf '%s\n' "${MOCK_MODEL_PATH_UID:-99999}"
                    exit 0
                    ;;
            esac
        fi
        if [ "${MOCK_TINY_CANONICAL_MODEL:-false}" = true ] \
            && [ -f "$last_argument" ] && [ ! -L "$last_argument" ]; then
            case " $* " in
                *' -c %s '*|*' -f %z '*)
                    tiny_header="$(sed -n '1p' "$last_argument" 2>/dev/null || true)"
                    case "$tiny_header" in
                        ARC_MOCK_CANONICAL_SHARD_MODEL_V1|ARC_MOCK_MODEL_WRONG_HASH_V1)
                            printf '4081004224\n'
                            exit 0
                            ;;
                        ARC_MOCK_MODEL_PARTIAL_BYTES=*)
                            printf '%s\n' "${tiny_header#ARC_MOCK_MODEL_PARTIAL_BYTES=}"
                            exit 0
                            ;;
                        ARC_MOCK_MODEL_WRONG_SIZE_BYTES=*)
                            printf '%s\n' "${tiny_header#ARC_MOCK_MODEL_WRONG_SIZE_BYTES=}"
                            exit 0
                            ;;
                    esac
                    ;;
            esac
        fi
        if [ "${MOCK_ROOT_OWNED_ANCESTORS:-false}" = true ] && [ -n "${MOCK_ROOT_OWNED_PREFIX:-}" ]; then
            case "${MOCK_ROOT_OWNED_PREFIX}/" in
                "${last_argument%/}/"*)
                    case " $* " in
                        *' %u '*)
                            printf '0\n'
                            exit 0
                            ;;
                        *' %a '*|*' %Lp '*)
                            if [ "${last_argument%/}" != "${MOCK_ROOT_OWNED_PREFIX%/}" ]; then
                                printf '755\n'
                                exit 0
                            fi
                            ;;
                    esac
                    ;;
            esac
        fi
        if [ -n "${MOCK_ROOT_OWNED_PREFIX:-}" ]; then
            case " $* :$last_argument" in
                *' %u '*":${MOCK_ROOT_OWNED_PREFIX}"|*' %u '*":${MOCK_ROOT_OWNED_PREFIX}/"*)
                    printf '0\n'
                    exit 0
                    ;;
            esac
        fi
        case " $* " in
            *' -c %u -- '*'.arc-chain-install-root '*|*' -f %u '*'.arc-chain-install-root '*)
                printf '%s\n' "${MOCK_INSTALL_MARKER_UID:-${MOCK_TARGET_UID:-1000}}"
                ;;
            *' -c %u -- '*'worker-policy.conf '*|*' -f %u '*'worker-policy.conf '*)
                printf '%s\n' "${MOCK_WORKER_POLICY_UID:-${MOCK_TARGET_UID:-1000}}"
                ;;
            *) /usr/bin/stat "$@" ;;
        esac
        ;;
    runuser)
        [ "${1:-}" = -u ] && [ "$#" -ge 4 ] || exit 2
        runuser_target="${2:-}"
        shift 2
        [ "${1:-}" = -- ] || exit 2
        shift
        [ -z "${ARC_TEST_AS_TARGET_LOG:-}" ] \
            || printf 'runuser %s %s\n' "$runuser_target" "$*" >>"$ARC_TEST_AS_TARGET_LOG"
        if [ "${MOCK_CURRENT_UID:-1000}" -eq 0 ] && [ "${MOCK_TARGET_UID:-1000}" -ne 0 ]; then
            case "${1:-}" in
                "${TMPDIR:-/tmp}"/arc-install.*)
                    printf 'runuser: permission denied traversing 0700 root TMP_DIR: %s\n' "$1" >&2
                    exit 126
                    ;;
            esac
            if [ -n "${MOCK_TARGET_UNREADABLE_PATH:-}" ]; then
                for runuser_arg in "$@"; do
                    if [ "$runuser_arg" = "$MOCK_TARGET_UNREADABLE_PATH" ]; then
                        exit 1
                    fi
                done
            fi
        fi
        export MOCK_EXECUTING_AS_USER="$runuser_target"
        "$@"
        ;;
    sudo)
        printf '%s %s\n' "$command_name" "$*" >>"${MOCK_SERVICE_LOG:?MOCK_SERVICE_LOG is required}"
        if [ "${1:-}" = -v ]; then exit 0; fi
        sudo_as_root=true
        if [ "${1:-}" = -u ] && [ "$#" -ge 3 ]; then
            sudo_as_root=false
            sudo_target="${2:-}"
            shift 2
            [ "${1:-}" != -- ] || shift
            [ -z "${ARC_TEST_AS_TARGET_LOG:-}" ] \
                || printf 'sudo -u %s %s\n' "$sudo_target" "$*" >>"$ARC_TEST_AS_TARGET_LOG"
            if [ "${MOCK_CURRENT_UID:-1000}" -eq 0 ] && [ "${MOCK_TARGET_UID:-1000}" -ne 0 ]; then
                case "${1:-}" in
                    "${TMPDIR:-/tmp}"/arc-install.*)
                        printf 'sudo: permission denied traversing 0700 root TMP_DIR: %s\n' "$1" >&2
                        exit 126
                        ;;
                esac
                if [ -n "${MOCK_TARGET_UNREADABLE_PATH:-}" ]; then
                    for sudo_arg in "$@"; do
                        if [ "$sudo_arg" = "$MOCK_TARGET_UNREADABLE_PATH" ]; then
                            exit 1
                        fi
                    done
                fi
            fi
            export MOCK_EXECUTING_AS_USER="$sudo_target"
        fi
        if [ -n "${MOCK_SUDO_FAIL_ONCE_COMMAND:-}" ] \
            && [ "${1:-}" = "$MOCK_SUDO_FAIL_ONCE_COMMAND" ]; then
            sudo_fail_marker="${MOCK_SUDO_FAIL_ONCE_FILE:?MOCK_SUDO_FAIL_ONCE_FILE is required when sudo failure injection is active}"
            if [ ! -e "$sudo_fail_marker" ]; then
                : >"$sudo_fail_marker"
                printf 'sudo: a password is required\n' >&2
                exit 1
            fi
        fi
        if [ "${MOCK_SUDO_EXECUTE:-false}" = true ]; then
            if [ "$sudo_as_root" = true ]; then
                export MOCK_EXECUTING_AS_ROOT=true
            fi
            "$@"
        else
            exit 0
        fi
        ;;
    systemctl)
        printf '%s %s\n' "$command_name" "$*" >>"${MOCK_SERVICE_LOG:?MOCK_SERVICE_LOG is required}"
        arguments=" $* "
        if [ -n "${MOCK_SERVICE_FAIL_MATCH:-}" ]; then
            case "$arguments" in
                *"${MOCK_SERVICE_FAIL_MATCH}"*)
                    marker="${MOCK_SERVICE_FAIL_ONCE_FILE:?MOCK_SERVICE_FAIL_ONCE_FILE is required when failure injection is active}"
                    if [ ! -e "$marker" ]; then
                        : >"$marker"
                        exit 1
                    fi
                    ;;
                esac
        fi
        state_dir="${MOCK_SYSTEMD_STATE_DIR:-}"
        [ -z "$state_dir" ] || mkdir -p "$state_dir"
        systemd_default_state() {
            state_kind="$1" state_unit="$2"
            case "$state_unit:$state_kind" in
                arc-node.service:active) printf '%s\n' "${MOCK_SYSTEMD_NODE_ACTIVE:-false}" ;;
                arc-node.service:enabled) printf '%s\n' "${MOCK_SYSTEMD_NODE_ENABLED:-false}" ;;
                arc-node-update.timer:active) printf '%s\n' "${MOCK_SYSTEMD_UPDATER_ACTIVE:-false}" ;;
                arc-node-update.timer:enabled) printf '%s\n' "${MOCK_SYSTEMD_UPDATER_ENABLED:-false}" ;;
                arc-updater.timer:active) printf '%s\n' "${MOCK_LEGACY_UPDATER_ACTIVE:-false}" ;;
                arc-updater.timer:enabled) printf '%s\n' "${MOCK_LEGACY_UPDATER_ENABLED:-false}" ;;
                arc-updater.service:active) printf '%s\n' "${MOCK_LEGACY_UPDATER_SERVICE_ACTIVE:-false}" ;;
                arc-updater.service:enabled) printf '%s\n' "${MOCK_LEGACY_UPDATER_SERVICE_ENABLED:-false}" ;;
                *) printf 'false\n' ;;
            esac
        }
        systemd_read_state() {
            state_kind="$1" state_unit="$2"
            state_file="$state_dir/${state_unit}.${state_kind}"
            if [ -n "$state_dir" ] && [ -f "$state_file" ]; then
                sed -n '1p' "$state_file"
            else
                systemd_default_state "$state_kind" "$state_unit"
            fi
        }
        systemd_write_state() {
            state_kind="$1" state_unit="$2" state_value="$3"
            [ -z "$state_dir" ] || printf '%s\n' "$state_value" >"$state_dir/${state_unit}.${state_kind}"
        }
        set -- "$@"
        [ "${1:-}" != --user ] || shift
        action="${1:-}"
        shift || true
        case "$action" in
            show-environment) exit 0 ;;
            show)
                property=''
                for candidate in "$@"; do
                    case "$candidate" in
                        --property=*) property="${candidate#--property=}" ;;
                    esac
                done
                restart_delay="${MOCK_SYSTEMD_RESTART_DELAY_POLLS:-}"
                restart_counter_file="$state_dir/arc-node.service.restart-polls"
                restart_seen_file="$state_dir/arc-node.service.restart-mainpid-seen"
                restart_polls=0
                if [ -n "$state_dir" ] && [ -f "$restart_counter_file" ]; then
                    restart_polls="$(sed -n '1p' "$restart_counter_file")"
                fi
                case "$property" in
                    MainPID)
                        [ -n "${MOCK_SYSTEMD_MAIN_PID:-}" ] || exit 1
                        if [ -n "$restart_delay" ] && [ -n "$state_dir" ]; then
                            if [ -f "$restart_seen_file" ]; then
                                restart_polls=$((restart_polls + 1))
                                printf '%s\n' "$restart_polls" >"$restart_counter_file"
                            else
                                : >"$restart_seen_file"
                            fi
                        fi
                        if [ -n "$restart_delay" ] && [ "$restart_polls" -gt "$restart_delay" ]; then
                            printf '%s\n' "${MOCK_SYSTEMD_MAIN_PID_AFTER:?delayed restart requires MOCK_SYSTEMD_MAIN_PID_AFTER}"
                        else
                            printf '%s\n' "$MOCK_SYSTEMD_MAIN_PID"
                        fi
                        ;;
                    ActiveState)
                        if [ -n "$restart_delay" ] && [ "$restart_polls" -gt 0 ] \
                            && [ "$restart_polls" -le "$restart_delay" ]; then
                            printf 'deactivating\n'
                        elif [ -n "$restart_delay" ] && [ "$restart_polls" -gt "$restart_delay" ]; then
                            printf 'active\n'
                        elif [ "${MOCK_SYSTEMD_NODE_ACTIVE:-false}" = true ]; then
                            printf 'active\n'
                        else
                            printf 'inactive\n'
                        fi
                        ;;
                    SubState)
                        if [ -n "$restart_delay" ] && [ "$restart_polls" -gt 0 ] \
                            && [ "$restart_polls" -le "$restart_delay" ]; then
                            printf 'stop-sigterm\n'
                        elif [ -n "$restart_delay" ] && [ "$restart_polls" -gt "$restart_delay" ]; then
                            printf 'running\n'
                        elif [ "${MOCK_SYSTEMD_NODE_ACTIVE:-false}" = true ]; then
                            printf 'running\n'
                        else
                            printf 'dead\n'
                        fi
                        ;;
                    *) exit 1 ;;
                esac
                exit 0
                ;;
            is-active|is-enabled)
                state_kind=active
                [ "$action" != is-enabled ] || state_kind=enabled
                for candidate in "$@"; do
                    case "$candidate" in --quiet|--*) continue ;; esac
                    state_unit="$candidate"
                done
                if [ "$(systemd_read_state "$state_kind" "$state_unit")" = true ]; then
                    exit 0
                fi
                exit 1
                ;;
            start|restart|stop|enable|disable)
                now=false
                for candidate in "$@"; do
                    case "$candidate" in
                        --now) now=true ;;
                        --*) ;;
                        *)
                            case "$action" in
                                start|restart) systemd_write_state active "$candidate" true ;;
                                stop) systemd_write_state active "$candidate" false ;;
                                enable)
                                    systemd_write_state enabled "$candidate" true
                                    [ "$now" = false ] || systemd_write_state active "$candidate" true ;;
                                disable)
                                    systemd_write_state enabled "$candidate" false
                                    [ "$now" = false ] || systemd_write_state active "$candidate" false ;;
                            esac
                            ;;
                    esac
                done
                exit 0
                ;;
        esac
        exit 0
        ;;
    launchctl)
        printf '%s %s\n' "$command_name" "$*" >>"${MOCK_SERVICE_LOG:?MOCK_SERVICE_LOG is required}"
        launchd_state_dir="${MOCK_LAUNCHD_STATE_DIR:-}"
        [ -z "$launchd_state_dir" ] || mkdir -p "$launchd_state_dir"
        launchd_label_state() {
            launchd_label="$1"
            launchd_file="$launchd_state_dir/${launchd_label}.loaded"
            if [ -n "$launchd_state_dir" ] && [ -f "$launchd_file" ]; then
                sed -n '1p' "$launchd_file"
                return
            fi
            case "$launchd_label" in
                network.arc.node) printf '%s\n' "${MOCK_LAUNCHD_NODE_LOADED:-false}" ;;
                network.arc.update) printf '%s\n' "${MOCK_LAUNCHD_UPDATER_LOADED:-false}" ;;
                com.arc.inference) printf '%s\n' "${MOCK_LEGACY_LAUNCHD_NODE_LOADED:-false}" ;;
                com.arc.updater) printf '%s\n' "${MOCK_LEGACY_LAUNCHD_UPDATER_LOADED:-false}" ;;
                *) printf 'false\n' ;;
            esac
        }
        launchd_set_state() {
            launchd_label="$1" launchd_value="$2"
            [ -z "$launchd_state_dir" ] \
                || printf '%s\n' "$launchd_value" >"$launchd_state_dir/${launchd_label}.loaded"
        }
        launchd_label_pid() {
            case "$1" in
                network.arc.node) printf '%s\n' "${MOCK_LAUNCHD_NODE_PID:-}" ;;
                com.arc.inference) printf '%s\n' "${MOCK_LEGACY_LAUNCHD_NODE_PID:-}" ;;
                *) printf '\n' ;;
            esac
        }
        case " $* " in
            *' print-disabled '*)
                printf 'disabled services = {\n'
                [ "${MOCK_LAUNCHD_NODE_DISABLED:-false}" = true ] \
                    && printf '    "network.arc.node" => true\n'
                [ "${MOCK_LAUNCHD_UPDATER_DISABLED:-false}" = true ] \
                    && printf '    "network.arc.update" => true\n'
                printf '}\n'
                exit 0
                ;;
            *' print '*)
                launchd_target="${2:-}"
                launchd_label="${launchd_target##*/}"
                case "$launchd_target" in
                    gui/[0-9]*|user/[0-9]*)
                        case "$launchd_target" in
                            */network.arc.node|*/network.arc.update|*/com.arc.inference|*/com.arc.updater)
                                if [ "$(launchd_label_state "$launchd_label")" = true ]; then
                                    launchd_pid="$(launchd_label_pid "$launchd_label")"
                                    if [ -n "$launchd_pid" ] \
                                        && kill -0 "$launchd_pid" 2>/dev/null; then
                                        printf '    pid = %s\n' "$launchd_pid"
                                    fi
                                    exit 0
                                fi
                                exit 1 ;;
                            *)
                                if [ "${MOCK_LAUNCHD_GUI_AVAILABLE:-true}" = true ]; then
                                    exit 0
                                fi
                                exit 1 ;;
                        esac
                        ;;
                esac
                ;;
            *' bootout '*)
                launchd_target="${2:-}"
                launchd_set_state "${launchd_target##*/}" false
                exit 0
                ;;
            *' bootstrap '*)
                launchd_plist="${3:-}"
                case "$launchd_plist" in
                    *com.arc.inference.plist) launchd_set_state com.arc.inference true ;;
                    *com.arc.updater.plist) launchd_set_state com.arc.updater true ;;
                    *network.arc.node.plist) launchd_set_state network.arc.node true ;;
                    *network.arc.update.plist) launchd_set_state network.arc.update true ;;
                esac
                exit 0
                ;;
        esac
        exit 0
        ;;
    ps)
        case " $* " in
            *' -axo pid=,uid=,rss=,command='*)
                if [ -n "${MOCK_PS_RSS_ROWS:-}" ]; then
                    printf '%s\n' "$MOCK_PS_RSS_ROWS"
                fi
                exit 0
                ;;
            *' -axo pid=,uid=,command='*)
                if [ -n "${MOCK_PS_ALL_ROWS:-}" ]; then
                    while read -r mock_pid mock_uid mock_command; do
                        [ -n "$mock_pid" ] || continue
                        kill -0 "$mock_pid" 2>/dev/null \
                            && printf '%s %s %s\n' "$mock_pid" "$mock_uid" "$mock_command"
                    done <<< "$MOCK_PS_ALL_ROWS"
                fi
                exit 0
                ;;
            *' -o uid='*)
                if [ -n "${MOCK_PS_EXPECT_PID:-}" ]; then
                    requested_pid=""
                    prev_arg=""
                    for arg in "$@"; do
                        if [ "$prev_arg" = -p ]; then requested_pid="$arg"; fi
                        prev_arg="$arg"
                    done
                    [ "$requested_pid" = "$MOCK_PS_EXPECT_PID" ] || exit 1
                fi
                printf '%s\n' "${MOCK_PS_UID:-${MOCK_TARGET_UID:-1000}}"
                ;;
            *' -o rss='*)
                if [ -n "${MOCK_PS_EXPECT_PID:-}" ]; then
                    requested_pid=""
                    prev_arg=""
                    for arg in "$@"; do
                        if [ "$prev_arg" = -p ]; then requested_pid="$arg"; fi
                        prev_arg="$arg"
                    done
                    [ "$requested_pid" = "$MOCK_PS_EXPECT_PID" ] || exit 1
                fi
                printf '%s\n' "${MOCK_PS_PID_RSS:-0}"
                ;;
            *' -o command='*)
                if [ -n "${MOCK_PS_EXPECT_PID:-}" ]; then
                    requested_pid=""
                    prev_arg=""
                    for arg in "$@"; do
                        if [ "$prev_arg" = -p ]; then requested_pid="$arg"; fi
                        prev_arg="$arg"
                    done
                    [ "$requested_pid" = "$MOCK_PS_EXPECT_PID" ] || exit 1
                fi
                if [ -n "${MOCK_PS_COMMAND:-}" ]; then
                    printf '%s\n' "$MOCK_PS_COMMAND"
                else
                    /bin/ps "$@"
                fi
                ;;
            *) /bin/ps "$@" ;;
        esac
        ;;
    *)
        printf 'unsupported mock command name: %s\n' "$command_name" >&2
        exit 2
        ;;
esac
