fn terminal_settlement_marker_account(
    address: Address,
    code_hash: Hash256,
    storage_root: Hash256,
) -> Account {
    let mut account = Account::new(address, 0);
    account.nonce = 1;
    account.code_hash = code_hash;
    account.storage_root = storage_root;
    account
}

fn terminal_settlement_probe_epoch(tag: u8) -> Hash256 {
    let prefix = arc_types::transaction::RECOVERY_REWARD_PROBE_PREFIX;
    let mut bytes = [tag; 32];
    bytes[..prefix.len()].copy_from_slice(&prefix);
    Hash256(bytes)
}

fn terminal_settlement_recovered_payload(
    state: &StateDB,
    coordinator: Address,
    worker: Address,
    assignment_epoch: Hash256,
    job_nonce: u64,
    attestation_hash: Hash256,
) -> CommunityRewardApprovalPayload {
    use arc_types::transaction::CommunityInferenceRewardBody;

    let model_id = Hash256([11; 32]);
    let input = "ARC";
    let input_hash = arc_crypto::hash_bytes(input.as_bytes());
    let max_tokens = 1;
    let job_id = CommunityInferenceRewardBody::derive_job_id(
        &coordinator,
        &assignment_epoch,
        job_nonce,
        &model_id,
        &input_hash,
        max_tokens,
    );
    let expires_at_height = state.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS;
    let mut payload = test_verified_settlement_payload(job_id, expires_at_height);
    payload.coordinator_id = format!("0x{}", coordinator.to_hex());
    payload.input = input.to_string();
    payload.reward.coordinator = coordinator;
    payload.reward.assignment_epoch = assignment_epoch;
    payload.reward.job_nonce = job_nonce;
    payload.reward.worker = worker;
    payload.reward.model_id = model_id;
    payload.reward.input_hash = input_hash;
    payload.reward.max_tokens = max_tokens;
    payload.reward.worker_certificate.attestation_hash = attestation_hash;
    if let Some(context) = state.recovery_context() {
        payload.reward.recovery_epoch = context.recovery_epoch;
        payload.reward.validator_set_id = context.validator_set_id;
        payload.reward.transaction_domain = context.domain_hash();
    }
    payload
}

fn terminal_settlement_sign_worker_attestation(
    fixture: &ReleaseOnVerificationFixture,
    input: &str,
    nonce: u64,
) -> (Transaction, Vec<u32>, Hash256) {
    let prompt = fixture.model.encode(input);
    let (output_tokens, output_hash) = fixture.model.generate(&prompt, 1, &[]);
    let mut attestation = Transaction {
        tx_type: TxType::InferenceAttestation,
        from: fixture.worker.address(),
        nonce,
        body: TxBody::InferenceAttestation(arc_types::transaction::InferenceAttestationBody {
            model_id: fixture.model_id,
            input_hash: arc_crypto::hash_bytes(input.as_bytes()),
            output_hash,
            challenge_period: 100,
            bond: 0,
            beneficiary: None,
        }),
        fee: 0,
        gas_limit: 0,
        hash: Hash256::ZERO,
        signature: arc_crypto::Signature::null(),
        sig_verified: false,
    };
    attestation
        .sign_in_domain(&fixture.worker, &fixture.transaction_domain)
        .unwrap();
    (attestation, output_tokens, output_hash)
}

fn assert_terminal_conflict_no_reward_matrix(
    settlement: &Value,
    expected_status: &str,
    expected_job_id: Hash256,
    expected_worker: Address,
    expected_scope: &str,
    expected_prior_job_id: Option<Hash256>,
) {
    assert_eq!(settlement["status"], expected_status);
    assert_eq!(settlement["tx_type"], "0x25");
    assert!(settlement["tx_hash"].is_null());
    assert_eq!(
        settlement["job_id"],
        format!("0x{}", expected_job_id.to_hex())
    );
    assert_eq!(
        settlement["worker"],
        format!("0x{}", expected_worker.to_hex())
    );
    assert_eq!(settlement["submitted"], false);
    assert_eq!(settlement["included"], false);
    assert_eq!(settlement["confirmed"], false);
    assert!(settlement["success"].is_null());
    assert!(settlement["block_height"].is_null());
    assert!(settlement["block_hash"].is_null());
    assert!(settlement["index"].is_null());
    assert!(settlement["reward_base"].is_null());
    assert!(settlement["reward_arc"].is_null());
    assert!(settlement["receipt_url"].is_null());
    assert_eq!(settlement["retry_running"], false);
    assert_eq!(settlement["marker_scope"], expected_scope);
    match expected_prior_job_id {
        Some(prior_job_id) => assert_eq!(
            settlement["prior_job_id"],
            format!("0x{}", prior_job_id.to_hex())
        ),
        None => assert!(settlement["prior_job_id"].is_null()),
    }
}

#[test]
fn terminal_marker_conflict_matches_v3_legacy_spoof_and_domain_rules() {
    use arc_types::transaction::CommunityInferenceRewardBody;

    let (validators, state, temporary) = recovered_six_validator_state();
    let coordinator = validators[0].address();
    let worker_addr = arc_crypto::hash_bytes(b"terminal-conflict-worker");
    let prior_cert_job = arc_crypto::hash_bytes(b"prior-cert-job");
    let prior_probe_job = arc_crypto::hash_bytes(b"prior-probe-job");

    let empty_payload = terminal_settlement_recovered_payload(
        &state,
        coordinator,
        worker_addr,
        terminal_settlement_probe_epoch(0x40),
        10,
        arc_crypto::hash_bytes(b"terminal-conflict-empty-cert"),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, &empty_payload.reward),
        None
    );
    assert!(!non_v3_legacy_marker_address_occupied(
        &state,
        &empty_payload.reward
    ));

    let spoofed_shapes = [
        Account::new(Hash256::ZERO, 1),
        {
            let mut account =
                terminal_settlement_marker_account(Hash256::ZERO, worker_addr, prior_cert_job);
            account.balance = 1;
            account
        },
        {
            let mut account =
                terminal_settlement_marker_account(Hash256::ZERO, worker_addr, prior_cert_job);
            account.staked_balance = 1;
            account
        },
        {
            let mut account =
                terminal_settlement_marker_account(Hash256::ZERO, worker_addr, prior_cert_job);
            account.nonce = 0;
            account
        },
        {
            let mut account =
                terminal_settlement_marker_account(Hash256::ZERO, worker_addr, prior_cert_job);
            account.nonce = 2;
            account
        },
        terminal_settlement_marker_account(Hash256::ZERO, Hash256::ZERO, prior_cert_job),
    ];
    for (shape_index, spoof) in spoofed_shapes.iter().enumerate() {
        for slot in 0..3u8 {
            let tag = 0x10u8 + (shape_index as u8) * 4 + slot;
            let spoof_payload = terminal_settlement_recovered_payload(
                &state,
                coordinator,
                worker_addr,
                terminal_settlement_probe_epoch(tag),
                100 + u64::from(tag),
                arc_crypto::hash_bytes(format!("spoof-cert-{shape_index}-{slot}").as_bytes()),
            );
            let spoof_reward = &spoof_payload.reward;
            let target_address = match slot {
                0 => CommunityInferenceRewardBody::marker_address(
                    &spoof_reward.chain_domain,
                    &spoof_reward.job_id,
                ),
                1 => CommunityInferenceRewardBody::certificate_marker_address(
                    &spoof_reward.chain_domain,
                    &spoof_reward.worker,
                    &spoof_reward.worker_certificate.attestation_hash,
                ),
                _ => CommunityInferenceRewardBody::recovery_probe_marker_address(
                    &spoof_reward.chain_domain,
                    &spoof_reward.assignment_epoch,
                )
                .unwrap(),
            };
            let mut candidate = spoof.clone();
            candidate.address = target_address;
            state.update_account(&target_address, candidate);
            assert_eq!(committed_reward_marker_conflict(&state, spoof_reward), None);
            assert!(!non_v3_legacy_marker_address_occupied(&state, spoof_reward));
        }
    }

    let legacy_case_payload = terminal_settlement_recovered_payload(
        &state,
        coordinator,
        worker_addr,
        terminal_settlement_probe_epoch(0x41),
        11,
        arc_crypto::hash_bytes(b"terminal-conflict-legacy-cert"),
    );
    let legacy_reward = &legacy_case_payload.reward;
    let legacy_job = CommunityInferenceRewardBody::marker_address(
        &legacy_reward.chain_domain,
        &legacy_reward.job_id,
    );
    let legacy_cert = CommunityInferenceRewardBody::certificate_marker_address(
        &legacy_reward.chain_domain,
        &legacy_reward.worker,
        &legacy_reward.worker_certificate.attestation_hash,
    );
    let legacy_probe = CommunityInferenceRewardBody::recovery_probe_marker_address(
        &legacy_reward.chain_domain,
        &legacy_reward.assignment_epoch,
    )
    .unwrap();

    state.update_account(
        &legacy_probe,
        terminal_settlement_marker_account(legacy_probe, coordinator, prior_probe_job),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, legacy_reward),
        Some(CommittedRewardMarkerConflict::RecoveryProbe {
            scope: CommittedRewardMarkerScope::Legacy,
            prior_job_id: Some(prior_probe_job),
        })
    );
    state.update_account(
        &legacy_cert,
        terminal_settlement_marker_account(legacy_cert, worker_addr, prior_cert_job),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, legacy_reward),
        Some(CommittedRewardMarkerConflict::WorkerCertificate {
            scope: CommittedRewardMarkerScope::Legacy,
            prior_job_id: Some(prior_cert_job),
        })
    );
    state.update_account(
        &legacy_job,
        terminal_settlement_marker_account(legacy_job, worker_addr, legacy_reward.output_hash),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, legacy_reward),
        Some(CommittedRewardMarkerConflict::Job {
            scope: CommittedRewardMarkerScope::Legacy,
        })
    );

    let mut wrong_chain_domain = legacy_reward.clone();
    wrong_chain_domain.chain_domain = arc_crypto::hash_bytes(b"other-chain-domain");
    assert_eq!(
        committed_reward_marker_conflict(&state, &wrong_chain_domain),
        None
    );
    let mut wrong_recovery_epoch = legacy_reward.clone();
    wrong_recovery_epoch.recovery_epoch += 1;
    assert_eq!(
        committed_reward_marker_conflict(&state, &wrong_recovery_epoch),
        None
    );
    let mut wrong_validator_set = legacy_reward.clone();
    wrong_validator_set.validator_set_id += 1;
    assert_eq!(
        committed_reward_marker_conflict(&state, &wrong_validator_set),
        None
    );
    let mut wrong_tx_domain = legacy_reward.clone();
    wrong_tx_domain.transaction_domain = arc_crypto::hash_bytes(b"other-tx-domain");
    assert_eq!(
        committed_reward_marker_conflict(&state, &wrong_tx_domain),
        None
    );

    let v3_case_payload = terminal_settlement_recovered_payload(
        &state,
        coordinator,
        worker_addr,
        terminal_settlement_probe_epoch(0x42),
        12,
        arc_crypto::hash_bytes(b"terminal-conflict-v3-cert"),
    );
    let v3_reward = &v3_case_payload.reward;
    let v3_job =
        CommunityInferenceRewardBody::v3_marker_address(&v3_reward.chain_domain, &v3_reward.job_id);
    let v3_cert = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &v3_reward.chain_domain,
        &v3_reward.worker,
        &v3_reward.worker_certificate.attestation_hash,
    );
    let v3_probe = CommunityInferenceRewardBody::v3_recovery_probe_marker_address(
        &v3_reward.chain_domain,
        &v3_reward.assignment_epoch,
    )
    .unwrap();

    state.update_account(
        &v3_probe,
        terminal_settlement_marker_account(v3_probe, coordinator, prior_probe_job),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, v3_reward),
        Some(CommittedRewardMarkerConflict::RecoveryProbe {
            scope: CommittedRewardMarkerScope::V3,
            prior_job_id: Some(prior_probe_job),
        })
    );
    state.update_account(
        &v3_cert,
        terminal_settlement_marker_account(v3_cert, worker_addr, v3_reward.job_id),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, v3_reward),
        Some(CommittedRewardMarkerConflict::WorkerCertificate {
            scope: CommittedRewardMarkerScope::V3,
            prior_job_id: None,
        })
    );
    state.update_account(
        &v3_cert,
        terminal_settlement_marker_account(v3_cert, worker_addr, prior_cert_job),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, v3_reward),
        Some(CommittedRewardMarkerConflict::WorkerCertificate {
            scope: CommittedRewardMarkerScope::V3,
            prior_job_id: Some(prior_cert_job),
        })
    );
    state.update_account(
        &v3_job,
        terminal_settlement_marker_account(v3_job, worker_addr, v3_reward.output_hash),
    );
    assert_eq!(
        committed_reward_marker_conflict(&state, v3_reward),
        Some(CommittedRewardMarkerConflict::Job {
            scope: CommittedRewardMarkerScope::V3,
        })
    );

    let legacy_state = StateDB::with_genesis(&[]);
    assert_ne!(legacy_state.active_protocol_version().major, 3);
    let legacy_payload = terminal_settlement_recovered_payload(
        &legacy_state,
        coordinator,
        worker_addr,
        terminal_settlement_probe_epoch(0x43),
        13,
        arc_crypto::hash_bytes(b"terminal-conflict-nonv3-cert"),
    );
    let legacy_state_cert = CommunityInferenceRewardBody::certificate_marker_address(
        &legacy_payload.reward.chain_domain,
        &legacy_payload.reward.worker,
        &legacy_payload.reward.worker_certificate.attestation_hash,
    );
    legacy_state.update_account(&legacy_state_cert, Account::new(legacy_state_cert, 1));
    assert_eq!(
        committed_reward_marker_conflict(&legacy_state, &legacy_payload.reward),
        None
    );
    assert!(non_v3_legacy_marker_address_occupied(
        &legacy_state,
        &legacy_payload.reward
    ));
    legacy_state.update_account(
        &legacy_state_cert,
        terminal_settlement_marker_account(legacy_state_cert, worker_addr, prior_cert_job),
    );
    assert_eq!(
        committed_reward_marker_conflict(&legacy_state, &legacy_payload.reward),
        Some(CommittedRewardMarkerConflict::WorkerCertificate {
            scope: CommittedRewardMarkerScope::Legacy,
            prior_job_id: Some(prior_cert_job),
        })
    );

    let _ = std::fs::remove_dir_all(temporary);
}

#[tokio::test]
async fn duplicate_certificate_probe_and_pruned_job_markers_stop_without_retry_or_false_receipt() {
    use arc_types::transaction::{
        CommunityInferenceRewardBody, CommunityRewardValidatorApproval, WorkerInferenceCertificate,
    };

    let fixture = ReleaseOnVerificationFixture::build(false).await;
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let prior_cert_job = arc_crypto::hash_bytes(b"prior-mined-cert-job");
    let (expected_attestation, _, _) =
        terminal_settlement_sign_worker_attestation(&fixture, "ARC", 0);
    let cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &chain_domain,
        &fixture.worker.address(),
        &expected_attestation.hash,
    );
    fixture.coordinator.state.update_account(
        &cert_marker,
        terminal_settlement_marker_account(cert_marker, fixture.worker.address(), prior_cert_job),
    );

    let job = fixture.start_job().await;
    assert_eq!(job.attestation_hash, expected_attestation.hash);
    let response = released_answer(job.run).await;
    let Json(submitted) = job.submit.await.unwrap().unwrap();
    assert_eq!(response["success"], true);
    assert_eq!(response["inference"]["output"], job.result.output);
    assert_eq!(response["inference"]["output_hash"], job.result.output_hash);
    assert_eq!(response["verification"]["quorum_verified"], true);
    assert!(response.get("answer_release").is_none());
    assert_eq!(submitted["settlement"], response["settlement"]);
    assert_terminal_conflict_no_reward_matrix(
        &response["settlement"],
        "reward_certificate_already_paid",
        job.job_hash,
        fixture.worker.address(),
        "v3",
        Some(prior_cert_job),
    );
    assert_eq!(
        response["settlement"]["worker_attestation_hash"],
        format!("0x{}", job.attestation_hash.to_hex())
    );
    assert!(
        response["settlement"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("not newly rewarded"))
    );
    assert_eq!(fixture.approval_request_count(), 0);
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());
    assert!(
        fixture
            .coordinator
            .community_verified_settlements
            .is_empty()
    );
    assert!(
        !settlement_journal_file(&fixture.coordinator, job.job_hash)
            .unwrap()
            .exists()
    );
    let unpaid = unpaid_verified_settlements(&fixture.coordinator, fixture.worker.address());
    assert_eq!((unpaid.total, unpaid.for_worker), (0, 0));
    assert_eq!(fixture.coordinator.mempool.len(), 0);
    let (status, _) = community_reward_job(
        AxumState(fixture.coordinator.clone()),
        axum::extract::Path(format!("0x{}", job.job_hash.to_hex())),
    )
    .await
    .expect_err("unsubmitted duplicate-certificate job must not fabricate a receipt");
    assert_eq!(status, StatusCode::NOT_FOUND);

    let probe_epoch = terminal_settlement_probe_epoch(0x77);
    let prior_probe_job = arc_crypto::hash_bytes(b"prior-mined-probe-job");
    let (probe_attestation, probe_tokens, probe_output_hash) =
        terminal_settlement_sign_worker_attestation(&fixture, "ARC", 1);
    let probe_job_id = CommunityInferenceRewardBody::derive_job_id(
        &fixture.coordinator.validator_address,
        &probe_epoch,
        0,
        &fixture.model_id,
        &arc_crypto::hash_bytes(b"ARC"),
        1,
    );
    let probe_marker =
        CommunityInferenceRewardBody::v3_recovery_probe_marker_address(&chain_domain, &probe_epoch)
            .unwrap();
    fixture.coordinator.state.update_account(
        &probe_marker,
        terminal_settlement_marker_account(
            probe_marker,
            fixture.coordinator.validator_address,
            prior_probe_job,
        ),
    );
    let probe_item = WorkItem {
        job_id: probe_job_id.to_hex(),
        input: "ARC".to_string(),
        max_tokens: 1,
        model_id: Some(format!("0x{}", fixture.model_id.to_hex())),
        execution_profile: canonical_profile(),
        transaction_domain: Some(format!("0x{}", fixture.transaction_domain.to_hex())),
        expected_worker_id: Some(fixture.worker_id.clone()),
        submitted_at_unix_ms: 1,
        expires_at_unix_ms: u64::MAX,
    };
    let probe_result = WorkResult {
        output_tokens: Some(probe_tokens.clone()),
        job_id: probe_item.job_id.clone(),
        worker_id: fixture.worker_id.clone(),
        success: true,
        declined: false,
        output: fixture.model.decode(&probe_tokens),
        output_hash: format!("0x{}", probe_output_hash.to_hex()),
        tokens_generated: probe_tokens.len() as u64,
        total_ms: 1,
        ms_per_token: 1,
        engine: canonical_profile(),
        error: None,
        signed_attestation_hex: None,
    };
    let probe_approval_payload = build_verified_community_reward_payload(
        &fixture.coordinator,
        &probe_item,
        probe_epoch,
        0,
        &probe_result,
        &probe_attestation,
    )
    .unwrap();
    assert_eq!(
        validate_reward_approval_payload(&fixture.coordinator, &probe_approval_payload)
            .unwrap_err(),
        "recovery probe already has a mined reward receipt"
    );
    let dust_epoch = arc_crypto::hash_bytes(b"dust-legacy-approval-epoch");
    let (dust_attestation, dust_tokens, dust_output_hash) =
        terminal_settlement_sign_worker_attestation(&fixture, "ARC", 3);
    let dust_job_id = CommunityInferenceRewardBody::derive_job_id(
        &fixture.coordinator.validator_address,
        &dust_epoch,
        7,
        &fixture.model_id,
        &arc_crypto::hash_bytes(b"ARC"),
        1,
    );
    let dust_legacy_cert = CommunityInferenceRewardBody::certificate_marker_address(
        &chain_domain,
        &fixture.worker.address(),
        &dust_attestation.hash,
    );
    fixture
        .coordinator
        .state
        .update_account(&dust_legacy_cert, Account::new(dust_legacy_cert, 1));
    let dust_item = WorkItem {
        job_id: dust_job_id.to_hex(),
        ..probe_item.clone()
    };
    let dust_result = WorkResult {
        output_tokens: Some(dust_tokens.clone()),
        job_id: dust_item.job_id.clone(),
        output: fixture.model.decode(&dust_tokens),
        output_hash: format!("0x{}", dust_output_hash.to_hex()),
        tokens_generated: dust_tokens.len() as u64,
        ..probe_result.clone()
    };
    let dust_approval_payload = build_verified_community_reward_payload(
        &fixture.coordinator,
        &dust_item,
        dust_epoch,
        7,
        &dust_result,
        &dust_attestation,
    )
    .unwrap();
    validate_reward_approval_payload(&fixture.coordinator, &dust_approval_payload)
        .expect("dust-funded legacy account must not block v3 reward approval");
    let probe_settlement = submit_verified_community_reward(
        &fixture.coordinator,
        &probe_item,
        probe_epoch,
        0,
        &probe_result,
        &probe_attestation,
    )
    .await
    .unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &probe_settlement,
        "reward_recovery_probe_already_paid",
        probe_job_id,
        fixture.worker.address(),
        "v3",
        Some(prior_probe_job),
    );
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());
    assert!(
        fixture
            .coordinator
            .community_verified_settlements
            .is_empty()
    );

    let pruned_epoch = arc_crypto::hash_bytes(b"pruned-same-job-epoch");
    let (pruned_attestation, pruned_tokens, pruned_output_hash) =
        terminal_settlement_sign_worker_attestation(&fixture, "ARC", 2);
    let pruned_job_id = CommunityInferenceRewardBody::derive_job_id(
        &fixture.coordinator.validator_address,
        &pruned_epoch,
        5,
        &fixture.model_id,
        &arc_crypto::hash_bytes(b"ARC"),
        1,
    );
    let pruned_job_marker =
        CommunityInferenceRewardBody::v3_marker_address(&chain_domain, &pruned_job_id);
    fixture.coordinator.state.update_account(
        &pruned_job_marker,
        terminal_settlement_marker_account(
            pruned_job_marker,
            fixture.worker.address(),
            pruned_output_hash,
        ),
    );
    let pruned_item = WorkItem {
        job_id: pruned_job_id.to_hex(),
        ..probe_item.clone()
    };
    let pruned_result = WorkResult {
        output_tokens: Some(pruned_tokens.clone()),
        job_id: pruned_item.job_id.clone(),
        output: fixture.model.decode(&pruned_tokens),
        output_hash: format!("0x{}", pruned_output_hash.to_hex()),
        tokens_generated: pruned_tokens.len() as u64,
        ..probe_result.clone()
    };
    let pruned_settlement = submit_verified_community_reward(
        &fixture.coordinator,
        &pruned_item,
        pruned_epoch,
        5,
        &pruned_result,
        &pruned_attestation,
    )
    .await
    .unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &pruned_settlement,
        "reward_job_already_paid_receipt_unavailable",
        pruned_job_id,
        fixture.worker.address(),
        "v3",
        None,
    );
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());

    let (validators, recovered, temporary) = recovered_six_validator_state();
    let active = recovered.active_validators();
    let recovery = recovered.recovery_context().unwrap();
    let tx_domain = recovery.domain_hash();
    let worker_key = arc_crypto::KeyPair::generate_ed25519();
    let model_id = arc_crypto::hash_bytes(b"mined-precedence-model");
    let input_hash = arc_crypto::hash_bytes(b"ARC");
    let output_hash = arc_crypto::hash_bytes(b"ARC-out");
    let mut worker_tx = Transaction {
        tx_type: TxType::InferenceAttestation,
        from: worker_key.address(),
        nonce: 0,
        body: TxBody::InferenceAttestation(arc_types::transaction::InferenceAttestationBody {
            model_id,
            input_hash,
            output_hash,
            challenge_period: 100,
            bond: 0,
            beneficiary: None,
        }),
        fee: 0,
        gas_limit: 0,
        hash: Hash256::ZERO,
        signature: arc_crypto::Signature::null(),
        sig_verified: false,
    };
    worker_tx.sign_in_domain(&worker_key, &tx_domain).unwrap();
    let mined_epoch = arc_crypto::hash_bytes(b"mined-precedence-epoch");
    let mined_job_id = CommunityInferenceRewardBody::derive_job_id(
        &validators[0].address(),
        &mined_epoch,
        1,
        &model_id,
        &input_hash,
        1,
    );
    let mut reward_body = CommunityInferenceRewardBody {
        chain_domain,
        job_id: mined_job_id,
        coordinator: validators[0].address(),
        assignment_epoch: mined_epoch,
        job_nonce: 1,
        recovery_epoch: recovery.recovery_epoch,
        validator_set_id: recovery.validator_set_id,
        transaction_domain: tx_domain,
        worker: worker_key.address(),
        model_id,
        input_hash,
        output_hash,
        max_tokens: 1,
        expires_at_height: recovered.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS,
        worker_certificate: WorkerInferenceCertificate {
            attestation_hash: worker_tx.hash,
            nonce: worker_tx.nonce,
            challenge_period: 100,
            signature: worker_tx.signature.clone(),
        },
        validator_approvals: Vec::new(),
    };
    let commitment = reward_body.validator_approval_commitment();
    reward_body.validator_approvals = validators
        .iter()
        .take(5)
        .map(|key| {
            let signature = key.sign(&commitment).unwrap();
            CommunityRewardValidatorApproval::from_ed25519_signature(key.address(), signature)
                .unwrap()
        })
        .collect();
    let mut reward_tx = Transaction::new_community_inference_reward(
        validators[0].address(),
        reward_body.job_nonce,
        reward_body.clone(),
    );
    recovered
        .sign_transaction(&mut reward_tx, &validators[0])
        .unwrap();
    let (mined_block, receipts) = recovered
        .execute_block(std::slice::from_ref(&reward_tx), validators[0].address())
        .unwrap();
    assert!(receipts[0].success);

    let mut mined_node = fake_node_with_workers(Vec::new());
    mined_node.state = recovered.clone();
    mined_node.validator_address = validators[0].address();
    mined_node.validator_keypair = Some(Arc::new(validators[0].clone()));
    *mined_node.dag_validators.write() = active;
    let same_job_reconciled = reconcile_committed_community_reward(&mined_node, &reward_body)
        .unwrap()
        .expect("mined same-job receipt must resolve");
    let same_job_value = same_job_reconciled.into_settlement();
    assert_exact_reward_receipt_fields(
        &same_job_value,
        &arc_types::transaction::COMMUNITY_REWARD_TERMINAL_RECEIPT_FIELDS,
    );
    assert_eq!(same_job_value["status"], "mined_success");
    assert_eq!(same_job_value["confirmed"], true);
    assert_eq!(
        same_job_value["tx_hash"],
        format!("0x{}", reward_tx.hash.to_hex())
    );
    assert_eq!(same_job_value["block_height"], mined_block.header.height);

    let mut second_job_body = reward_body;
    second_job_body.job_nonce = 2;
    second_job_body.job_id = CommunityInferenceRewardBody::derive_job_id(
        &second_job_body.coordinator,
        &second_job_body.assignment_epoch,
        second_job_body.job_nonce,
        &second_job_body.model_id,
        &second_job_body.input_hash,
        second_job_body.max_tokens,
    );
    second_job_body.validator_approvals.clear();
    let diff_job_reconciled = reconcile_committed_community_reward(&mined_node, &second_job_body)
        .unwrap()
        .expect("different job with same mined certificate must classify as terminal conflict");
    let diff_job_value = diff_job_reconciled.into_settlement();
    assert_terminal_conflict_no_reward_matrix(
        &diff_job_value,
        "reward_certificate_already_paid",
        second_job_body.job_id,
        worker_key.address(),
        "v3",
        Some(mined_job_id),
    );

    let _ = std::fs::remove_dir_all(temporary);
}

#[tokio::test]
async fn early_release_resolves_committed_certificate_conflict_without_pending_or_retry() {
    use arc_types::transaction::CommunityInferenceRewardBody;

    let fixture = ReleaseOnVerificationFixture::build(true).await;
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let prior_cert_job = arc_crypto::hash_bytes(b"early-release-prior-job");
    let (expected_attestation, _, _) =
        terminal_settlement_sign_worker_attestation(&fixture, "ARC", 0);
    let cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &chain_domain,
        &fixture.worker.address(),
        &expected_attestation.hash,
    );
    fixture.coordinator.state.update_account(
        &cert_marker,
        terminal_settlement_marker_account(cert_marker, fixture.worker.address(), prior_cert_job),
    );

    let job = fixture.start_job().await;
    let response = released_answer(job.run).await;
    let Json(submitted) = job.submit.await.unwrap().unwrap();
    assert_eq!(response["success"], true);
    assert_eq!(response["verification"]["quorum_verified"], true);
    assert!(response.get("answer_release").is_none());
    assert!(submitted.get("answer_release").is_none());
    assert_eq!(submitted["settlement"], response["settlement"]);
    assert_terminal_conflict_no_reward_matrix(
        &response["settlement"],
        "reward_certificate_already_paid",
        job.job_hash,
        fixture.worker.address(),
        "v3",
        Some(prior_cert_job),
    );
    assert_eq!(fixture.approval_request_count(), 0);
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());
    assert!(
        fixture
            .coordinator
            .community_verified_settlements
            .is_empty()
    );
    assert!(
        !settlement_journal_file(&fixture.coordinator, job.job_hash)
            .unwrap()
            .exists()
    );
}

#[tokio::test]
async fn unpaid_capacity_and_high_water_exclude_committed_conflicts_but_count_legacy_spoofs() {
    use arc_types::transaction::CommunityInferenceRewardBody;

    let fixture = ReleaseOnVerificationFixture::build(true).await;
    fixture.open_approvals();
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let worker_addr = fixture.worker.address();

    for index in 0..VERIFIED_SETTLEMENT_RELEASE_HIGH_WATER {
        let cert_hash = arc_crypto::hash_bytes(format!("conflicted-cert-{index}").as_bytes());
        let prior_job = arc_crypto::hash_bytes(format!("conflicted-prior-{index}").as_bytes());
        let assignment_epoch = if index == 0 {
            terminal_settlement_probe_epoch(0x91)
        } else {
            arc_crypto::hash_bytes(format!("conflicted-epoch-{index}").as_bytes())
        };
        let payload = terminal_settlement_recovered_payload(
            &fixture.coordinator.state,
            fixture.coordinator.validator_address,
            worker_addr,
            assignment_epoch,
            index + 1,
            cert_hash,
        );
        let job_id = payload.reward.job_id;
        if index == 0 {
            let probe_marker = CommunityInferenceRewardBody::v3_recovery_probe_marker_address(
                &chain_domain,
                &assignment_epoch,
            )
            .unwrap();
            fixture.coordinator.state.update_account(
                &probe_marker,
                terminal_settlement_marker_account(
                    probe_marker,
                    fixture.coordinator.validator_address,
                    prior_job,
                ),
            );
        } else if index % 2 == 0 {
            let v3_cert = CommunityInferenceRewardBody::v3_certificate_marker_address(
                &chain_domain,
                &worker_addr,
                &cert_hash,
            );
            fixture.coordinator.state.update_account(
                &v3_cert,
                terminal_settlement_marker_account(v3_cert, worker_addr, prior_job),
            );
        } else {
            let legacy_cert = CommunityInferenceRewardBody::certificate_marker_address(
                &chain_domain,
                &worker_addr,
                &cert_hash,
            );
            fixture.coordinator.state.update_account(
                &legacy_cert,
                terminal_settlement_marker_account(legacy_cert, worker_addr, prior_job),
            );
        }
        fixture.coordinator.community_verified_settlements.insert(
            job_id,
            VerifiedCommunitySettlement {
                output_tokens: None,
                payload,
                verified_at_unix_ms: 1,
                attempts: 1,
                retry_running: false,
                last_error: None,
            },
        );
    }

    let unpaid_before = unpaid_verified_settlements(&fixture.coordinator, worker_addr);
    assert_eq!((unpaid_before.total, unpaid_before.for_worker), (0, 0));

    let job = fixture.start_job().await;
    let response = released_answer(job.run).await;
    let Json(submitted) = job.submit.await.unwrap().unwrap();
    assert_eq!(response["answer_release"]["settlement"], "pending");
    assert_eq!(submitted["answer_release"], response["answer_release"]);
    wait_until("the eligible fresh reward reaches the mempool", || {
        fixture.reward_submitted(job.job_hash)
    })
    .await;
    assert_eq!(fixture.coordinator.community_verified_settlements.len(), 1);
    assert!(
        fixture
            .coordinator
            .community_verified_settlements
            .contains_key(&job.job_hash)
    );

    let spoof_worker = arc_crypto::hash_bytes(b"spoofed-legacy-capacity-worker");
    let budget = prospective_community_reward_budget(
        &fixture.coordinator,
        spoof_worker,
        fixture.coordinator.validator_address,
    );
    assert!(budget.worker_remaining_this_epoch >= 1);
    for index in 0..budget.worker_remaining_this_epoch {
        let cert_hash = arc_crypto::hash_bytes(format!("spoof-cert-{index}").as_bytes());
        let epoch = arc_crypto::hash_bytes(format!("spoof-epoch-{index}").as_bytes());
        let payload = terminal_settlement_recovered_payload(
            &fixture.coordinator.state,
            fixture.coordinator.validator_address,
            spoof_worker,
            epoch,
            index + 1,
            cert_hash,
        );
        let legacy_cert = CommunityInferenceRewardBody::certificate_marker_address(
            &chain_domain,
            &spoof_worker,
            &cert_hash,
        );
        fixture
            .coordinator
            .state
            .update_account(&legacy_cert, Account::new(legacy_cert, 1));
        fixture.coordinator.community_verified_settlements.insert(
            payload.reward.job_id,
            VerifiedCommunitySettlement {
                output_tokens: None,
                payload,
                verified_at_unix_ms: 1,
                attempts: 0,
                retry_running: false,
                last_error: None,
            },
        );
    }
    let spoof_unpaid = unpaid_verified_settlements(&fixture.coordinator, spoof_worker);
    assert_eq!(spoof_unpaid.for_worker, budget.worker_remaining_this_epoch);
    assert!(
        require_issuance_capacity_counting_unpaid(&fixture.coordinator, spoof_worker, spoof_unpaid)
            .is_err()
    );
}

#[test]
fn durable_journal_prune_and_restart_replay_drop_committed_conflicts_and_fail_closed_on_corruption()
{
    use arc_types::transaction::CommunityInferenceRewardBody;

    let (validators, state, temporary) = recovered_six_validator_state();
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let coordinator = validators[0].address();
    let worker_addr = arc_crypto::hash_bytes(b"durable-replay-worker");
    let journal_dir = Arc::new(
        state
            .persistence_dir()
            .unwrap()
            .join("community-settlements"),
    );
    let make_node = || {
        let mut node = fake_node_with_workers(Vec::new());
        node.state = state.clone();
        node.validator_address = coordinator;
        node.community_settlement_journal_dir = Some(journal_dir.clone());
        node
    };

    let unpaid_payload = terminal_settlement_recovered_payload(
        &state,
        coordinator,
        worker_addr,
        arc_crypto::hash_bytes(b"durable-unpaid-epoch"),
        1,
        arc_crypto::hash_bytes(b"durable-unpaid-cert"),
    );
    let v3_cert_payload = terminal_settlement_recovered_payload(
        &state,
        coordinator,
        worker_addr,
        arc_crypto::hash_bytes(b"durable-v3-cert-epoch"),
        2,
        arc_crypto::hash_bytes(b"durable-v3-cert"),
    );
    let legacy_probe_payload = terminal_settlement_recovered_payload(
        &state,
        coordinator,
        worker_addr,
        terminal_settlement_probe_epoch(0x33),
        3,
        arc_crypto::hash_bytes(b"durable-probe-cert"),
    );

    let first = make_node();
    retain_verified_settlement(&first, unpaid_payload.clone()).unwrap();
    retain_verified_settlement(&first, v3_cert_payload.clone()).unwrap();
    retain_verified_settlement(&first, legacy_probe_payload.clone()).unwrap();

    let unpaid_legacy_cert = CommunityInferenceRewardBody::certificate_marker_address(
        &chain_domain,
        &worker_addr,
        &unpaid_payload.reward.worker_certificate.attestation_hash,
    );
    state.update_account(&unpaid_legacy_cert, Account::new(unpaid_legacy_cert, 1));
    let v3_cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &chain_domain,
        &worker_addr,
        &v3_cert_payload.reward.worker_certificate.attestation_hash,
    );
    state.update_account(
        &v3_cert_marker,
        terminal_settlement_marker_account(
            v3_cert_marker,
            worker_addr,
            arc_crypto::hash_bytes(b"durable-prior-v3"),
        ),
    );
    let legacy_probe_marker = CommunityInferenceRewardBody::recovery_probe_marker_address(
        &chain_domain,
        &legacy_probe_payload.reward.assignment_epoch,
    )
    .unwrap();
    state.update_account(
        &legacy_probe_marker,
        terminal_settlement_marker_account(
            legacy_probe_marker,
            coordinator,
            arc_crypto::hash_bytes(b"durable-prior-probe"),
        ),
    );

    assert_eq!(prune_verified_settlements(&first).unwrap(), 2);
    assert_eq!(first.community_verified_settlements.len(), 1);
    assert!(
        first
            .community_verified_settlements
            .contains_key(&unpaid_payload.reward.job_id)
    );
    assert!(
        settlement_journal_file(&first, unpaid_payload.reward.job_id)
            .unwrap()
            .is_file()
    );
    assert!(
        !settlement_journal_file(&first, v3_cert_payload.reward.job_id)
            .unwrap()
            .exists()
    );
    assert!(
        !settlement_journal_file(&first, legacy_probe_payload.reward.job_id)
            .unwrap()
            .exists()
    );

    persist_verified_settlement_journal(&first, &v3_cert_payload, 1).unwrap();
    persist_verified_settlement_journal(&first, &legacy_probe_payload, 1).unwrap();
    let restarted = make_node();
    let replayed = replay_verified_settlement_journal(&restarted).unwrap();
    assert_eq!(replayed, vec![unpaid_payload.reward.job_id]);
    assert_eq!(restarted.community_verified_settlements.len(), 1);
    assert!(
        !settlement_journal_file(&restarted, v3_cert_payload.reward.job_id)
            .unwrap()
            .exists()
    );
    assert!(
        !settlement_journal_file(&restarted, legacy_probe_payload.reward.job_id)
            .unwrap()
            .exists()
    );

    let corrupt_tx_hash = arc_crypto::hash_bytes(b"corrupt-index-tx");
    let mut corrupt_tx = Transaction::new_community_inference_reward(
        coordinator,
        unpaid_payload.reward.job_nonce,
        unpaid_payload.reward.clone(),
    );
    corrupt_tx.hash = corrupt_tx_hash;
    corrupt_tx.tx_type = TxType::Transfer;
    state
        .full_transactions
        .insert(corrupt_tx_hash.0, corrupt_tx);
    assert!(prune_verified_settlements(&restarted).is_err());
    let corrupt_index_restart = make_node();
    assert!(replay_verified_settlement_journal(&corrupt_index_restart).is_err());
    state.full_transactions.remove(&corrupt_tx_hash.0);

    let unpaid_journal_path =
        settlement_journal_file(&restarted, unpaid_payload.reward.job_id).unwrap();
    std::fs::write(&unpaid_journal_path, b"{not-json").unwrap();
    let corrupt_journal_restart = make_node();
    assert!(
        replay_verified_settlement_journal(&corrupt_journal_restart)
            .unwrap_err()
            .contains("decode settlement journal entry")
    );

    let _ = std::fs::remove_dir_all(temporary);
}

#[tokio::test]
async fn mid_flight_retry_race_and_status_replay_paths_prune_without_resurrecting_retries() {
    use arc_types::transaction::CommunityInferenceRewardBody;

    let fixture = ReleaseOnVerificationFixture::build(true).await;
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let prior_job_id = arc_crypto::hash_bytes(b"race-competing-prior-job");

    let job = fixture.start_job().await;
    let response = released_answer(job.run).await;
    let Json(submitted) = job.submit.await.unwrap().unwrap();
    assert_eq!(response["answer_release"]["settlement"], "pending");
    assert_eq!(
        submitted["settlement"]["status"],
        "verified_pending_approval"
    );
    assert_eq!(submitted["settlement"]["retry_running"], true);
    assert_eq!(fixture.coordinator.runtime_tasks.lock().len(), 1);

    wait_until("all five approvers to be asked", || {
        fixture.approval_request_count() >= 5
    })
    .await;

    let cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &chain_domain,
        &fixture.worker.address(),
        &job.attestation_hash,
    );
    fixture.coordinator.state.update_account(
        &cert_marker,
        terminal_settlement_marker_account(cert_marker, fixture.worker.address(), prior_job_id),
    );
    fixture.open_approvals();

    let mut tasks = std::mem::take(&mut *fixture.coordinator.runtime_tasks.lock());
    let joined = tokio::time::timeout(Duration::from_secs(30), tasks.join_next())
        .await
        .expect("retry task exits promptly after mid-flight committed marker conflict");
    assert!(matches!(joined, Some(Ok(()))));
    assert!(tasks.is_empty());
    assert!(
        !fixture
            .coordinator
            .community_verified_settlements
            .contains_key(&job.job_hash)
    );
    assert!(
        !settlement_journal_file(&fixture.coordinator, job.job_hash)
            .unwrap()
            .exists()
    );
    assert_eq!(fixture.coordinator.mempool.len(), 0);
    assert_eq!(fixture.approval_request_count(), 5);

    let probe_epoch = terminal_settlement_probe_epoch(0x55);
    let replay_cert_hash = arc_crypto::hash_bytes(b"status-replay-cert");
    let replay_prior_job = arc_crypto::hash_bytes(b"status-replay-prior-job");
    let replay_payload = terminal_settlement_recovered_payload(
        &fixture.coordinator.state,
        fixture.coordinator.validator_address,
        fixture.worker.address(),
        probe_epoch,
        99,
        replay_cert_hash,
    );
    let replay_job_id = replay_payload.reward.job_id;
    let replay_cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &chain_domain,
        &fixture.worker.address(),
        &replay_cert_hash,
    );
    fixture.coordinator.state.update_account(
        &replay_cert_marker,
        terminal_settlement_marker_account(
            replay_cert_marker,
            fixture.worker.address(),
            replay_prior_job,
        ),
    );

    let reinsert_retained = || {
        persist_verified_settlement_journal(&fixture.coordinator, &replay_payload, 1).unwrap();
        fixture.coordinator.community_verified_settlements.insert(
            replay_job_id,
            VerifiedCommunitySettlement {
                output_tokens: None,
                payload: replay_payload.clone(),
                verified_at_unix_ms: 1,
                attempts: 1,
                retry_running: false,
                last_error: None,
            },
        );
    };

    reinsert_retained();
    let probe_replay = {
        let _gate = fixture
            .coordinator
            .community_verified_settlements_gate
            .lock();
        recovery_probe_status_response(
            &fixture.coordinator,
            probe_epoch,
            replay_job_id,
            Some(&fixture.worker_id),
        )
        .unwrap()
        .expect("retained recovery probe record resolves without deadlock")
    };
    assert_terminal_conflict_no_reward_matrix(
        &probe_replay["settlement"],
        "reward_certificate_already_paid",
        replay_job_id,
        fixture.worker.address(),
        "v3",
        Some(replay_prior_job),
    );

    let Json(by_job) = community_reward_job(
        AxumState(fixture.coordinator.clone()),
        axum::extract::Path(format!("0x{}", replay_job_id.to_hex())),
    )
    .await
    .unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &by_job,
        "reward_certificate_already_paid",
        replay_job_id,
        fixture.worker.address(),
        "v3",
        Some(replay_prior_job),
    );
    assert!(
        !fixture
            .coordinator
            .community_verified_settlements
            .contains_key(&replay_job_id)
    );
    assert!(
        !settlement_journal_file(&fixture.coordinator, replay_job_id)
            .unwrap()
            .exists()
    );
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());

    reinsert_retained();
    let dropped_tx_hash = arc_crypto::hash_bytes(b"dropped-mempool-reward-tx");
    fixture.coordinator.community_reward_submissions.insert(
        replay_job_id,
        CommunityRewardSubmission {
            worker: fixture.worker.address(),
            output_hash: replay_payload.reward.output_hash,
            tx_hash: dropped_tx_hash,
            approvals: 5,
        },
    );
    let Json(by_receipt) = community_reward_receipt(
        AxumState(fixture.coordinator.clone()),
        axum::extract::Path(format!("0x{}", dropped_tx_hash.to_hex())),
    )
    .await
    .unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &by_receipt,
        "reward_certificate_already_paid",
        replay_job_id,
        fixture.worker.address(),
        "v3",
        Some(replay_prior_job),
    );
    assert_eq!(
        by_receipt["previous_tx_hash"],
        format!("0x{}", dropped_tx_hash.to_hex())
    );
    assert!(
        !fixture
            .coordinator
            .community_verified_settlements
            .contains_key(&replay_job_id)
    );
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());

    reinsert_retained();
    let replay_submit_result = WorkResult {
        output_tokens: None,
        job_id: format!("0x{}", replay_job_id.to_hex()),
        worker_id: fixture.worker_id.clone(),
        success: true,
        declined: false,
        output: replay_payload.output.clone(),
        output_hash: format!("0x{}", replay_payload.reward.output_hash.to_hex()),
        tokens_generated: 1,
        total_ms: 1,
        ms_per_token: 1,
        engine: canonical_profile(),
        error: None,
        signed_attestation_hex: None,
    };
    let Json(by_submit) = community_submit_work(
        AxumState(fixture.coordinator.clone()),
        Json(replay_submit_result),
    )
    .await
    .unwrap();
    assert_eq!(by_submit["idempotent_replay"], true);
    assert_terminal_conflict_no_reward_matrix(
        &by_submit["settlement"],
        "reward_certificate_already_paid",
        replay_job_id,
        fixture.worker.address(),
        "v3",
        Some(replay_prior_job),
    );
    assert!(
        !fixture
            .coordinator
            .community_verified_settlements
            .contains_key(&replay_job_id)
    );
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());

    reinsert_retained();
    schedule_verified_settlement_retry(&fixture.coordinator, replay_job_id);
    assert!(
        !fixture
            .coordinator
            .community_verified_settlements
            .contains_key(&replay_job_id)
    );
    assert!(fixture.coordinator.runtime_tasks.lock().is_empty());
}

#[tokio::test]
async fn transient_failure_still_retries_and_honors_shutdown_cancellation() {
    let fixture = ReleaseOnVerificationFixture::build(false).await;
    fixture.approvals_fail.store(true, Ordering::SeqCst);
    fixture.open_approvals();

    let job = fixture.start_job().await;
    let response = released_answer(job.run).await;
    let Json(submitted) = job.submit.await.unwrap().unwrap();
    assert_eq!(response["success"], true);
    assert_eq!(response["verification"]["quorum_verified"], true);
    assert_eq!(
        response["settlement"]["status"],
        "verified_pending_approval"
    );
    assert_eq!(response["settlement"]["submitted"], false);
    assert_eq!(response["settlement"]["retry_running"], true);
    assert_eq!(submitted["settlement"], response["settlement"]);
    assert!(
        settlement_journal_file(&fixture.coordinator, job.job_hash)
            .unwrap()
            .is_file()
    );
    let unpaid = unpaid_verified_settlements(&fixture.coordinator, fixture.worker.address());
    assert_eq!((unpaid.total, unpaid.for_worker), (1, 1));
    assert_eq!(fixture.coordinator.runtime_tasks.lock().len(), 1);

    fixture.approvals_fail.store(false, Ordering::SeqCst);
    wait_until(
        "transiently failed inline reward reaches the mempool",
        || fixture.reward_submitted(job.job_hash),
    )
    .await;
    assert_eq!(fixture.coordinator.mempool.len(), 1);

    fixture._shutdown.send(true).unwrap();
    let mut tasks = std::mem::take(&mut *fixture.coordinator.runtime_tasks.lock());
    let joined = tokio::time::timeout(Duration::from_secs(30), tasks.join_next())
        .await
        .expect("retry task exits promptly on runtime shutdown");
    assert!(matches!(joined, Some(Ok(()))));
    assert!(tasks.is_empty());
    let record = fixture
        .coordinator
        .community_verified_settlements
        .get(&job.job_hash)
        .unwrap()
        .clone();
    assert!(!record.retry_running);
}

#[tokio::test]
async fn live_mempool_submission_and_submit_race_yield_to_committed_conflict_and_indexed_receipt() {
    use arc_types::transaction::{
        CommunityInferenceRewardBody, CommunityRewardValidatorApproval, WorkerInferenceCertificate,
    };

    let fixture = ReleaseOnVerificationFixture::build(true).await;
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let mut node = fixture.restarted_coordinator();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    node.runtime_shutdown = Some(shutdown_rx);

    let signer = arc_crypto::KeyPair::generate_ed25519();
    let mut live_tx = Transaction::new_transfer(signer.address(), Hash256([71; 32]), 1, 0);
    live_tx.sign(&signer).unwrap();
    let live_tx_hash = live_tx.hash;
    node.mempool.insert(live_tx).unwrap();
    assert!(node.mempool.contains(&live_tx_hash));

    let probe_epoch = terminal_settlement_probe_epoch(0x61);
    let cert_hash = arc_crypto::hash_bytes(b"live-mempool-conflict-cert");
    let competing_prior_job = arc_crypto::hash_bytes(b"live-mempool-competing-prior-job");
    let payload = terminal_settlement_recovered_payload(
        &node.state,
        node.validator_address,
        fixture.worker.address(),
        probe_epoch,
        201,
        cert_hash,
    );
    let job_id = payload.reward.job_id;
    let submission = CommunityRewardSubmission {
        worker: fixture.worker.address(),
        output_hash: payload.reward.output_hash,
        tx_hash: live_tx_hash,
        approvals: 5,
    };
    let seed_live_state = |target: &NodeState| {
        persist_verified_settlement_journal(target, &payload, 1).unwrap();
        target.community_verified_settlements.insert(
            job_id,
            VerifiedCommunitySettlement {
                output_tokens: None,
                payload: payload.clone(),
                verified_at_unix_ms: 1,
                attempts: 1,
                retry_running: false,
                last_error: None,
            },
        );
        target
            .community_reward_submissions
            .insert(job_id, submission.clone());
    };

    seed_live_state(&node);
    let Json(pending_job) = community_reward_job(
        AxumState(node.clone()),
        axum::extract::Path(format!("0x{}", job_id.to_hex())),
    )
    .await
    .unwrap();
    assert_eq!(pending_job["status"], "pending_mined_receipt");
    assert_eq!(pending_job["submitted"], true);
    assert_eq!(
        pending_job["tx_hash"],
        format!("0x{}", live_tx_hash.to_hex())
    );
    let Json(pending_receipt) = community_reward_receipt(
        AxumState(node.clone()),
        axum::extract::Path(format!("0x{}", live_tx_hash.to_hex())),
    )
    .await
    .unwrap();
    assert_eq!(pending_receipt["status"], "pending_mined_receipt");
    assert_eq!(pending_receipt["submitted"], true);

    let cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
        &chain_domain,
        &fixture.worker.address(),
        &cert_hash,
    );
    node.state.update_account(
        &cert_marker,
        terminal_settlement_marker_account(
            cert_marker,
            fixture.worker.address(),
            competing_prior_job,
        ),
    );
    assert!(node.mempool.contains(&live_tx_hash));

    let probe_response = {
        let _gate = node.community_verified_settlements_gate.lock();
        recovery_probe_status_response(&node, probe_epoch, job_id, Some(&fixture.worker_id))
            .unwrap()
            .expect("live-mempool conflicted recovery probe resolves without deadlock")
    };
    assert_terminal_conflict_no_reward_matrix(
        &probe_response["settlement"],
        "reward_certificate_already_paid",
        job_id,
        fixture.worker.address(),
        "v3",
        Some(competing_prior_job),
    );

    let outcome = attempt_verified_community_reward_outcome(&node, job_id)
        .await
        .unwrap();
    let SettlementAttemptOutcome::TerminalConflict { settlement, .. } = outcome else {
        panic!("committed conflict must supersede live mempool pending claim");
    };
    assert_terminal_conflict_no_reward_matrix(
        &settlement,
        "reward_certificate_already_paid",
        job_id,
        fixture.worker.address(),
        "v3",
        Some(competing_prior_job),
    );

    let Json(by_job) = community_reward_job(
        AxumState(node.clone()),
        axum::extract::Path(format!("0x{}", job_id.to_hex())),
    )
    .await
    .unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &by_job,
        "reward_certificate_already_paid",
        job_id,
        fixture.worker.address(),
        "v3",
        Some(competing_prior_job),
    );
    assert!(!node.community_verified_settlements.contains_key(&job_id));
    assert!(!node.community_reward_submissions.contains_key(&job_id));
    assert!(!settlement_journal_file(&node, job_id).unwrap().exists());
    assert!(node.runtime_tasks.lock().is_empty());

    seed_live_state(&node);
    let Json(by_receipt) = community_reward_receipt(
        AxumState(node.clone()),
        axum::extract::Path(format!("0x{}", live_tx_hash.to_hex())),
    )
    .await
    .unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &by_receipt,
        "reward_certificate_already_paid",
        job_id,
        fixture.worker.address(),
        "v3",
        Some(competing_prior_job),
    );
    assert_eq!(
        by_receipt["previous_tx_hash"],
        format!("0x{}", live_tx_hash.to_hex())
    );
    assert!(!node.community_verified_settlements.contains_key(&job_id));
    assert!(!node.community_reward_submissions.contains_key(&job_id));
    assert!(!settlement_journal_file(&node, job_id).unwrap().exists());
    assert!(node.runtime_tasks.lock().is_empty());

    seed_live_state(&node);
    let mismatch_submit = WorkResult {
        output_tokens: None,
        job_id: format!("0x{}", job_id.to_hex()),
        worker_id: fixture.worker_id.clone(),
        success: true,
        declined: false,
        output: payload.output.clone(),
        output_hash: format!("0x{}", Hash256([99; 32]).to_hex()),
        tokens_generated: 1,
        total_ms: 1,
        ms_per_token: 1,
        engine: canonical_profile(),
        error: None,
        signed_attestation_hex: None,
    };
    let (mismatch_status, _) =
        community_submit_work(AxumState(node.clone()), Json(mismatch_submit))
            .await
            .expect_err("mismatched replay semantics must still fail closed with 409");
    assert_eq!(mismatch_status, StatusCode::CONFLICT);
    let replay_submit = WorkResult {
        output_tokens: None,
        job_id: format!("0x{}", job_id.to_hex()),
        worker_id: fixture.worker_id.clone(),
        success: true,
        declined: false,
        output: payload.output.clone(),
        output_hash: format!("0x{}", payload.reward.output_hash.to_hex()),
        tokens_generated: 1,
        total_ms: 1,
        ms_per_token: 1,
        engine: canonical_profile(),
        error: None,
        signed_attestation_hex: None,
    };
    let Json(by_submit) = community_submit_work(AxumState(node.clone()), Json(replay_submit))
        .await
        .unwrap();
    assert_eq!(by_submit["idempotent_replay"], true);
    assert_terminal_conflict_no_reward_matrix(
        &by_submit["settlement"],
        "reward_certificate_already_paid",
        job_id,
        fixture.worker.address(),
        "v3",
        Some(competing_prior_job),
    );
    assert!(!node.community_verified_settlements.contains_key(&job_id));
    assert!(!node.community_reward_submissions.contains_key(&job_id));
    assert!(!settlement_journal_file(&node, job_id).unwrap().exists());
    assert!(node.runtime_tasks.lock().is_empty());

    seed_live_state(&node);
    let stale_pending = pending_mined_receipt_value(&node, job_id, &submission);
    let finalized_conflict =
        finalize_pending_mempool_submission(&node, job_id, &payload.reward, stale_pending).unwrap();
    assert_terminal_conflict_no_reward_matrix(
        &finalized_conflict,
        "reward_certificate_already_paid",
        job_id,
        fixture.worker.address(),
        "v3",
        Some(competing_prior_job),
    );
    assert!(!node.community_verified_settlements.contains_key(&job_id));
    assert!(!node.community_reward_submissions.contains_key(&job_id));
    assert!(!settlement_journal_file(&node, job_id).unwrap().exists());
    assert!(node.runtime_tasks.lock().is_empty());
    assert!(node.mempool.contains(&live_tx_hash));

    let fresh_payload = terminal_settlement_recovered_payload(
        &node.state,
        node.validator_address,
        fixture.worker.address(),
        arc_crypto::hash_bytes(b"live-mempool-fresh-epoch"),
        202,
        arc_crypto::hash_bytes(b"live-mempool-fresh-cert"),
    );
    let fresh_job_id = fresh_payload.reward.job_id;
    let fresh_submission = CommunityRewardSubmission {
        worker: fixture.worker.address(),
        output_hash: fresh_payload.reward.output_hash,
        tx_hash: live_tx_hash,
        approvals: 5,
    };
    persist_verified_settlement_journal(&node, &fresh_payload, 1).unwrap();
    node.community_verified_settlements.insert(
        fresh_job_id,
        VerifiedCommunitySettlement {
            output_tokens: None,
            payload: fresh_payload.clone(),
            verified_at_unix_ms: 1,
            attempts: 1,
            retry_running: false,
            last_error: None,
        },
    );
    node.community_reward_submissions
        .insert(fresh_job_id, fresh_submission.clone());
    let fresh_pending = pending_mined_receipt_value(&node, fresh_job_id, &fresh_submission);
    let finalized_fresh = finalize_pending_mempool_submission(
        &node,
        fresh_job_id,
        &fresh_payload.reward,
        fresh_pending.clone(),
    )
    .unwrap();
    assert_eq!(finalized_fresh, fresh_pending);
    assert_eq!(node.runtime_tasks.lock().len(), 1);
    shutdown_tx.send(true).unwrap();
    let mut fresh_tasks = std::mem::take(&mut *node.runtime_tasks.lock());
    let joined = tokio::time::timeout(Duration::from_secs(30), fresh_tasks.join_next())
        .await
        .expect("fresh pending retry task exits on shutdown");
    assert!(matches!(joined, Some(Ok(()))));
    assert!(fresh_tasks.is_empty());

    let (validators, recovered, temporary) = recovered_six_validator_state();
    let active = recovered.active_validators();
    let recovery = recovered.recovery_context().unwrap();
    let tx_domain = recovery.domain_hash();
    let worker_key = arc_crypto::KeyPair::generate_ed25519();
    let model_id = arc_crypto::hash_bytes(b"live-mempool-indexed-model");
    let input_hash = arc_crypto::hash_bytes(b"ARC");
    let output_hash = arc_crypto::hash_bytes(b"ARC-indexed-out");
    let mut worker_tx = Transaction {
        tx_type: TxType::InferenceAttestation,
        from: worker_key.address(),
        nonce: 0,
        body: TxBody::InferenceAttestation(arc_types::transaction::InferenceAttestationBody {
            model_id,
            input_hash,
            output_hash,
            challenge_period: 100,
            bond: 0,
            beneficiary: None,
        }),
        fee: 0,
        gas_limit: 0,
        hash: Hash256::ZERO,
        signature: arc_crypto::Signature::null(),
        sig_verified: false,
    };
    worker_tx.sign_in_domain(&worker_key, &tx_domain).unwrap();
    let mined_epoch = arc_crypto::hash_bytes(b"live-mempool-indexed-epoch");
    let mined_job_id = CommunityInferenceRewardBody::derive_job_id(
        &validators[0].address(),
        &mined_epoch,
        1,
        &model_id,
        &input_hash,
        1,
    );
    let mut reward_body = CommunityInferenceRewardBody {
        chain_domain,
        job_id: mined_job_id,
        coordinator: validators[0].address(),
        assignment_epoch: mined_epoch,
        job_nonce: 1,
        recovery_epoch: recovery.recovery_epoch,
        validator_set_id: recovery.validator_set_id,
        transaction_domain: tx_domain,
        worker: worker_key.address(),
        model_id,
        input_hash,
        output_hash,
        max_tokens: 1,
        expires_at_height: recovered.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS,
        worker_certificate: WorkerInferenceCertificate {
            attestation_hash: worker_tx.hash,
            nonce: worker_tx.nonce,
            challenge_period: 100,
            signature: worker_tx.signature.clone(),
        },
        validator_approvals: Vec::new(),
    };
    let commitment = reward_body.validator_approval_commitment();
    reward_body.validator_approvals = validators
        .iter()
        .take(5)
        .map(|key| {
            let signature = key.sign(&commitment).unwrap();
            CommunityRewardValidatorApproval::from_ed25519_signature(key.address(), signature)
                .unwrap()
        })
        .collect();
    let mut reward_tx = Transaction::new_community_inference_reward(
        validators[0].address(),
        reward_body.job_nonce,
        reward_body.clone(),
    );
    recovered
        .sign_transaction(&mut reward_tx, &validators[0])
        .unwrap();
    let (_, receipts) = recovered
        .execute_block(std::slice::from_ref(&reward_tx), validators[0].address())
        .unwrap();
    assert!(receipts[0].success);

    let mut mined_node = fake_node_with_workers(Vec::new());
    mined_node.state = recovered.clone();
    mined_node.validator_address = validators[0].address();
    mined_node.validator_keypair = Some(Arc::new(validators[0].clone()));
    *mined_node.dag_validators.write() = active;
    let alt_signer = arc_crypto::KeyPair::generate_ed25519();
    let mut alt_live_tx = Transaction::new_transfer(alt_signer.address(), Hash256([72; 32]), 1, 0);
    alt_live_tx.sign(&alt_signer).unwrap();
    let alt_live_hash = alt_live_tx.hash;
    mined_node.mempool.insert(alt_live_tx).unwrap();
    mined_node.community_reward_submissions.insert(
        mined_job_id,
        CommunityRewardSubmission {
            worker: worker_key.address(),
            output_hash,
            tx_hash: alt_live_hash,
            approvals: 5,
        },
    );
    let Json(mined_over_live) = community_reward_receipt(
        AxumState(mined_node.clone()),
        axum::extract::Path(format!("0x{}", alt_live_hash.to_hex())),
    )
    .await
    .unwrap();
    assert_eq!(mined_over_live["status"], "mined_success");
    assert_eq!(mined_over_live["confirmed"], true);
    assert_eq!(
        mined_over_live["tx_hash"],
        format!("0x{}", reward_tx.hash.to_hex())
    );

    let corrupt_payload = terminal_settlement_recovered_payload(
        &recovered,
        validators[0].address(),
        worker_key.address(),
        arc_crypto::hash_bytes(b"corrupt-live-receipt-epoch"),
        77,
        arc_crypto::hash_bytes(b"corrupt-live-receipt-cert"),
    );
    let corrupt_job_id = corrupt_payload.reward.job_id;
    let corrupt_tx_hash = arc_crypto::hash_bytes(b"corrupt-live-receipt-index");
    let mut corrupt_tx = Transaction::new_community_inference_reward(
        validators[0].address(),
        corrupt_payload.reward.job_nonce,
        corrupt_payload.reward.clone(),
    );
    corrupt_tx.hash = corrupt_tx_hash;
    corrupt_tx.tx_type = TxType::Transfer;
    recovered
        .full_transactions
        .insert(corrupt_tx_hash.0, corrupt_tx);
    let mut corrupt_live_tx =
        Transaction::new_transfer(alt_signer.address(), Hash256([73; 32]), 1, 1);
    corrupt_live_tx.sign(&alt_signer).unwrap();
    let corrupt_live_hash = corrupt_live_tx.hash;
    mined_node.mempool.insert(corrupt_live_tx).unwrap();
    mined_node.community_reward_submissions.insert(
        corrupt_job_id,
        CommunityRewardSubmission {
            worker: worker_key.address(),
            output_hash: corrupt_payload.reward.output_hash,
            tx_hash: corrupt_live_hash,
            approvals: 5,
        },
    );
    let (corrupt_status, _) = community_reward_receipt(
        AxumState(mined_node),
        axum::extract::Path(format!("0x{}", corrupt_live_hash.to_hex())),
    )
    .await
    .expect_err("corrupt chain index must fail closed ahead of a live mempool tx");
    assert_eq!(corrupt_status, StatusCode::CONFLICT);
    recovered.full_transactions.remove(&corrupt_tx_hash.0);

    let _ = std::fs::remove_dir_all(temporary);
}

#[tokio::test(flavor = "current_thread")]
async fn normal_indexed_mined_completion_emits_no_conflict_warning() {
    use arc_types::transaction::{
        CommunityInferenceRewardBody, CommunityRewardValidatorApproval, WorkerInferenceCertificate,
    };

    let (validators, recovered, temporary) = recovered_six_validator_state();
    let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
    let active = recovered.active_validators();
    let recovery = recovered.recovery_context().unwrap();
    let tx_domain = recovery.domain_hash();
    let worker_key = arc_crypto::KeyPair::generate_ed25519();
    let model_id = arc_crypto::hash_bytes(b"mined-log-check-model");
    let input_hash = arc_crypto::hash_bytes(b"ARC");
    let output_hash = arc_crypto::hash_bytes(b"ARC-mined-log-out");
    let mut worker_tx = Transaction {
        tx_type: TxType::InferenceAttestation,
        from: worker_key.address(),
        nonce: 0,
        body: TxBody::InferenceAttestation(arc_types::transaction::InferenceAttestationBody {
            model_id,
            input_hash,
            output_hash,
            challenge_period: 100,
            bond: 0,
            beneficiary: None,
        }),
        fee: 0,
        gas_limit: 0,
        hash: Hash256::ZERO,
        signature: arc_crypto::Signature::null(),
        sig_verified: false,
    };
    worker_tx.sign_in_domain(&worker_key, &tx_domain).unwrap();
    let mined_epoch = arc_crypto::hash_bytes(b"mined-log-check-epoch");
    let mined_job_id = CommunityInferenceRewardBody::derive_job_id(
        &validators[0].address(),
        &mined_epoch,
        1,
        &model_id,
        &input_hash,
        1,
    );
    let mut reward_body = CommunityInferenceRewardBody {
        chain_domain,
        job_id: mined_job_id,
        coordinator: validators[0].address(),
        assignment_epoch: mined_epoch,
        job_nonce: 1,
        recovery_epoch: recovery.recovery_epoch,
        validator_set_id: recovery.validator_set_id,
        transaction_domain: tx_domain,
        worker: worker_key.address(),
        model_id,
        input_hash,
        output_hash,
        max_tokens: 1,
        expires_at_height: recovered.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS,
        worker_certificate: WorkerInferenceCertificate {
            attestation_hash: worker_tx.hash,
            nonce: worker_tx.nonce,
            challenge_period: 100,
            signature: worker_tx.signature.clone(),
        },
        validator_approvals: Vec::new(),
    };
    let commitment = reward_body.validator_approval_commitment();
    reward_body.validator_approvals = validators
        .iter()
        .take(5)
        .map(|key| {
            let signature = key.sign(&commitment).unwrap();
            CommunityRewardValidatorApproval::from_ed25519_signature(key.address(), signature)
                .unwrap()
        })
        .collect();
    let mut reward_tx = Transaction::new_community_inference_reward(
        validators[0].address(),
        reward_body.job_nonce,
        reward_body.clone(),
    );
    recovered
        .sign_transaction(&mut reward_tx, &validators[0])
        .unwrap();
    let (_, receipts) = recovered
        .execute_block(std::slice::from_ref(&reward_tx), validators[0].address())
        .unwrap();
    assert!(receipts[0].success);

    let mut mined_node = fake_node_with_workers(Vec::new());
    let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    mined_node.runtime_shutdown = Some(shutdown_rx);
    mined_node.state = recovered.clone();
    mined_node.validator_address = validators[0].address();
    mined_node.validator_keypair = Some(Arc::new(validators[0].clone()));
    mined_node.community_settlement_journal_dir = recovered
        .persistence_dir()
        .map(|directory| Arc::new(directory.join("community-settlements")));
    *mined_node.dag_validators.write() = active;

    let mut mined_payload = test_verified_settlement_payload(
        mined_job_id,
        recovered.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS,
    );
    mined_payload.coordinator_id = format!("0x{}", validators[0].address().to_hex());
    mined_payload.reward = reward_body.clone();
    mined_payload.reward.validator_approvals.clear();
    persist_verified_settlement_journal(&mined_node, &mined_payload, 1).unwrap();
    mined_node.community_verified_settlements.insert(
        mined_job_id,
        VerifiedCommunitySettlement {
            output_tokens: None,
            payload: mined_payload,
            verified_at_unix_ms: 1,
            attempts: 1,
            retry_running: false,
            last_error: None,
        },
    );

    let logs = CapturedLogs::default();
    let _logging = logs.install();
    schedule_verified_settlement_retry(&mined_node, mined_job_id);
    assert_eq!(
        mined_node.runtime_tasks.lock().len(),
        1,
        "attach runtime shutdown to the fixture so the mined retry is tracked and joined"
    );
    let mut tasks = std::mem::take(&mut *mined_node.runtime_tasks.lock());
    let joined = tokio::time::timeout(Duration::from_secs(30), tasks.join_next())
        .await
        .expect("mined settlement retry task exits promptly");
    assert!(matches!(joined, Some(Ok(()))));
    assert!(tasks.is_empty());
    assert!(
        !mined_node
            .community_verified_settlements
            .contains_key(&mined_job_id)
    );
    assert!(
        !settlement_journal_file(&mined_node, mined_job_id)
            .unwrap()
            .exists()
    );
    let mined_logs = logs.text();
    assert!(
        !mined_logs.contains("committed chain marker conflict"),
        "normal indexed mined completion must not emit a conflict warning: {mined_logs}"
    );

    let mut competing_body = reward_body;
    competing_body.job_nonce = 2;
    competing_body.job_id = CommunityInferenceRewardBody::derive_job_id(
        &competing_body.coordinator,
        &competing_body.assignment_epoch,
        competing_body.job_nonce,
        &competing_body.model_id,
        &competing_body.input_hash,
        competing_body.max_tokens,
    );
    competing_body.validator_approvals.clear();
    let competing_job_id = competing_body.job_id;
    let mut competing_payload = test_verified_settlement_payload(
        competing_job_id,
        recovered.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS,
    );
    competing_payload.coordinator_id = format!("0x{}", validators[0].address().to_hex());
    competing_payload.reward = competing_body;
    persist_verified_settlement_journal(&mined_node, &competing_payload, 1).unwrap();
    mined_node.community_verified_settlements.insert(
        competing_job_id,
        VerifiedCommunitySettlement {
            output_tokens: None,
            payload: competing_payload,
            verified_at_unix_ms: 1,
            attempts: 1,
            retry_running: false,
            last_error: None,
        },
    );
    schedule_verified_settlement_retry(&mined_node, competing_job_id);
    assert!(mined_node.runtime_tasks.lock().is_empty());
    assert!(
        !mined_node
            .community_verified_settlements
            .contains_key(&competing_job_id)
    );
    let conflict_logs = logs.text();
    assert!(
        conflict_logs.contains("committed chain marker conflict"),
        "genuine committed marker conflict must emit the warning under the same capture guard: {conflict_logs}"
    );

    let _ = std::fs::remove_dir_all(temporary);
}
