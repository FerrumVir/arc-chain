#!/usr/bin/env bash
set -Eeuo pipefail

audit_release_npm_lockfiles() {
  local script_dir repo_root gate_script package

  if [ "$#" -ne 0 ]; then
    printf 'usage: %s\n' "$0" >&2
    exit 2
  fi

  script_dir="$(CDPATH='' cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
  repo_root="$(CDPATH='' cd -- "$script_dir/../.." && pwd -P)"
  gate_script="$repo_root/scripts/release/npm-audit-gate.py"

  if [ "$script_dir" != "$repo_root/scripts/release" ] || [ ! -f "$gate_script" ] || [ -L "$gate_script" ]; then
    printf 'audit-npm-lockfiles: missing release audit gate at %s\n' "$gate_script" >&2
    exit 2
  fi

  cd -- "$repo_root" || exit 2

  for package in dashboard desktop sdk sdk/typescript sdks/typescript; do
    if [ "$package" = sdks/typescript ]; then
      python3 -I -B scripts/release/npm-audit-gate.py --package "$package" --level low --omit-dev --lock-only
      python3 -I -B scripts/release/npm-audit-gate.py --package "$package" --level high --lock-only
    else
      python3 -I -B scripts/release/npm-audit-gate.py --package "$package" --level low --lock-only
    fi
  done
}

audit_release_npm_lockfiles "$@"
