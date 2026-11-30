#!/usr/bin/env bash
set -uo pipefail

TEST_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)"
status=0

for test_file in \
    "$TEST_DIR/static_contract_test.sh" \
    "$TEST_DIR/workflow_source_cleanliness_test.sh" \
    "$TEST_DIR/public_site_contract_test.sh" \
    "$TEST_DIR/community_diagnostics_contract_test.sh" \
    "$TEST_DIR/recovery_archive_contract_test.sh" \
    "$TEST_DIR/production_manifest_builder_test.sh" \
    "$TEST_DIR/postrelease_public_truth_test.sh" \
    "$TEST_DIR/postcutover_product_surfaces_test.sh" \
    "$TEST_DIR/owner_emergency_recovery_test.sh" \
    "$TEST_DIR/legacy_public_height_test.sh" \
    "$TEST_DIR/drive_prefreeze_gate_test.sh" \
    "$TEST_DIR/legacy_validator_set_contract_test.sh" \
    "$TEST_DIR/documentation_contract_test.sh" \
    "$TEST_DIR/legacy_operations_retirement_test.sh" \
    "$TEST_DIR/glib_backport_contract_test.sh" \
    "$TEST_DIR/curve25519_backport_contract_test.sh" \
    "$TEST_DIR/vendored_advisory_shadow_contract_test.sh" \
    "$TEST_DIR/supply_chain_semantic_test.sh" \
    "$TEST_DIR/memmap_soundness_contract_test.sh" \
    "$TEST_DIR/secret_scan_materialization_test.sh" \
    "$TEST_DIR/genesis_contract_test.sh" \
    "$TEST_DIR/pretag_artifact_test.sh" \
    "$TEST_DIR/unsigned_desktop_handoff_test.sh" \
    "$TEST_DIR/release_manifest_handoff_test.sh" \
    "$TEST_DIR/privileged_workflow_boundary_test.sh" \
    "$TEST_DIR/workflow_attempt_wait_test.sh" \
    "$TEST_DIR/macos_community_canary_test.sh" \
    "$TEST_DIR/release_publication_contract_test.sh" \
    "$TEST_DIR/published_artifact_acceptance_contract_test.sh" \
    "$TEST_DIR/validator_vault_rewrap_contract_test.sh" \
    "$TEST_DIR/validator_vault_restore_contract_test.sh" \
    "$TEST_DIR/cutover_handoff_commit_test.sh" \
    "$TEST_DIR/release_assembly_test.sh" \
    "$TEST_DIR/release_manifest_signature_test.sh" \
    "$TEST_DIR/signing_key_backup_behavior_test.sh" \
    "$TEST_DIR/installer_behavior_test.sh" \
    "$TEST_DIR/installer_shard_worker_test.sh" \
    "$TEST_DIR/installer_auto_model_test.sh" \
    "$TEST_DIR/installer_user_transaction_test.sh"
do
    printf '# %s\n' "${test_file##*/}"
    /bin/bash "$test_file" || status=1
done

printf '# %s\n' "test_packaged_appimage_live_gate.py"
python3 "$TEST_DIR/test_packaged_appimage_live_gate.py" || status=1

printf '# %s\n' "test_seal_macos_app_bundle.py"
python3 "$TEST_DIR/test_seal_macos_app_bundle.py" || status=1

printf '# %s\n' "test_ubuntu_server_smoke_script.py"
python3 "$TEST_DIR/test_ubuntu_server_smoke_script.py" || status=1

printf '# %s\n' "test_build_macos_package_provenance.py"
python3 "$TEST_DIR/../../scripts/recovery/test_build_macos_package_provenance.py" || status=1

printf '# %s\n' "test_desktop_update_profile.py"
python3 "$TEST_DIR/test_desktop_update_profile.py" || status=1

printf '# %s\n' "test_npm_audit_gate.py"
python3 -I -B "$TEST_DIR/test_npm_audit_gate.py" || status=1

printf '# %s\n' "test_headless_smoke_ownership.py"
python3 -I -B "$TEST_DIR/test_headless_smoke_ownership.py" || status=1

exit "$status"
