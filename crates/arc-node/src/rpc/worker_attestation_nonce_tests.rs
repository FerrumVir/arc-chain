mod worker_attestation_nonce_tests {
    use super::*;
    use crate::worker_attestation_nonce::{
        COMMUNITY_WORKER_ATTESTATION_CHALLENGE_PERIOD, DURABLE_ATTESTATION_NONCE_BASE,
        WorkerAttestationNonceStore, reserve_and_sign_community_attestation,
    };
    use arc_types::transaction::{
        CommunityInferenceRewardBody, CommunityRewardValidatorApproval, InferenceAttestationBody,
        WorkerInferenceCertificate, inference_reward_treasury_address,
    };

    struct TempDirCleanup(std::path::PathBuf);

    impl Drop for TempDirCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct RecoveredFixture {
        validators: Vec<arc_crypto::KeyPair>,
        state: Arc<arc_state::StateDB>,
        _temp_dir: TempDirCleanup,
    }

    struct RewardJobSpec {
        assignment_epoch: Hash256,
        job_nonce: u64,
        recovery_epoch: u64,
        validator_set_id: u64,
        transaction_domain: Hash256,
        max_tokens: u32,
        approver_count: usize,
    }

    fn worker_balance(state: &arc_state::StateDB, worker: Hash256) -> u64 {
        state
            .get_account(&worker)
            .map(|account| account.balance)
            .unwrap_or(0)
    }

    fn worker_nonce(state: &arc_state::StateDB, worker: Hash256) -> u64 {
        state
            .get_account(&worker)
            .map(|account| account.nonce)
            .unwrap_or(0)
    }

    fn treasury_balance(state: &arc_state::StateDB, treasury: Hash256) -> u64 {
        state
            .get_account(&treasury)
            .expect("reward treasury account must exist")
            .balance
    }

    fn assert_account_state(
        state: &arc_state::StateDB,
        worker: Hash256,
        treasury: Hash256,
        expected_worker: u64,
        expected_treasury: u64,
    ) {
        assert_eq!(worker_balance(state, worker), expected_worker);
        assert_eq!(treasury_balance(state, treasury), expected_treasury);
        assert_eq!(worker_nonce(state, worker), 0);
    }

    fn build_legacy_zero_nonce_attestation(
        worker: &arc_crypto::KeyPair,
        model_id: Hash256,
        input: &str,
        output_hash: Hash256,
        transaction_domain: Hash256,
    ) -> (arc_types::Transaction, String) {
        let mut tx = arc_types::Transaction {
            tx_type: arc_types::TxType::InferenceAttestation,
            from: worker.address(),
            nonce: 0,
            body: arc_types::TxBody::InferenceAttestation(InferenceAttestationBody {
                model_id,
                input_hash: arc_crypto::hash_bytes(input.as_bytes()),
                output_hash,
                challenge_period: COMMUNITY_WORKER_ATTESTATION_CHALLENGE_PERIOD,
                bond: 0,
                beneficiary: None,
            }),
            fee: 0,
            gas_limit: 0,
            hash: Hash256::ZERO,
            signature: arc_crypto::Signature::null(),
            sig_verified: false,
        };
        tx.sign_in_domain(worker, &transaction_domain).unwrap();
        let hex = format!("0x{}", hex::encode(bincode::serialize(&tx).unwrap()));
        (tx, hex)
    }

    fn build_work_item(
        job_id: Hash256,
        input: &str,
        max_tokens: u32,
        model_id: Hash256,
        transaction_domain: Hash256,
    ) -> WorkItem {
        WorkItem {
            job_id: format!("0x{}", job_id.to_hex()),
            input: input.to_string(),
            max_tokens,
            model_id: Some(format!("0x{}", model_id.to_hex())),
            execution_profile: canonical_profile(),
            transaction_domain: Some(format!("0x{}", transaction_domain.to_hex())),
            expected_worker_id: None,
            submitted_at_unix_ms: 1,
            expires_at_unix_ms: u64::MAX,
        }
    }

    fn coordinator_verify_attestation_hex(
        signed_hex: &str,
        worker_id: &str,
        work_item: &WorkItem,
        output_hash: Hash256,
        transaction_domain: Hash256,
    ) -> arc_types::Transaction {
        let tx = decode_and_verify_worker_attestation_in_domain(
            signed_hex,
            worker_id,
            Some(transaction_domain),
        )
        .expect("coordinator must decode and verify domain-bound worker attestation");
        validate_worker_attestation_for_job(&tx, work_item, output_hash)
            .expect("worker attestation must match assigned job and output hash");
        tx
    }

    fn build_reward_tx(
        state: &arc_state::StateDB,
        validators: &[arc_crypto::KeyPair],
        worker_attestation: &arc_types::Transaction,
        spec: &RewardJobSpec,
    ) -> (Hash256, arc_types::Transaction) {
        let arc_types::TxBody::InferenceAttestation(attestation) = &worker_attestation.body else {
            panic!("worker certificate must wrap an InferenceAttestation");
        };
        let coordinator = validators[0].address();
        let job_id = CommunityInferenceRewardBody::derive_job_id(
            &coordinator,
            &spec.assignment_epoch,
            spec.job_nonce,
            &attestation.model_id,
            &attestation.input_hash,
            spec.max_tokens,
        );
        let mut body = CommunityInferenceRewardBody {
            chain_domain: CommunityInferenceRewardBody::expected_chain_domain(),
            job_id,
            coordinator,
            assignment_epoch: spec.assignment_epoch,
            job_nonce: spec.job_nonce,
            recovery_epoch: spec.recovery_epoch,
            validator_set_id: spec.validator_set_id,
            transaction_domain: spec.transaction_domain,
            worker: worker_attestation.from,
            model_id: attestation.model_id,
            input_hash: attestation.input_hash,
            output_hash: attestation.output_hash,
            max_tokens: spec.max_tokens,
            expires_at_height: state.height() + COMMUNITY_REWARD_EXPIRY_BLOCKS,
            worker_certificate: WorkerInferenceCertificate {
                attestation_hash: worker_attestation.hash,
                nonce: worker_attestation.nonce,
                challenge_period: attestation.challenge_period,
                signature: worker_attestation.signature.clone(),
            },
            validator_approvals: Vec::new(),
        };
        let commitment = body.validator_approval_commitment();
        body.validator_approvals = validators
            .iter()
            .take(spec.approver_count)
            .map(|validator| {
                CommunityRewardValidatorApproval::from_ed25519_signature(
                    validator.address(),
                    validator.sign(&commitment).unwrap(),
                )
                .unwrap()
            })
            .collect();
        let mut reward = arc_types::Transaction::new_community_inference_reward(
            coordinator,
            spec.job_nonce,
            body,
        );
        state.sign_transaction(&mut reward, &validators[0]).unwrap();
        (job_id, reward)
    }

    fn assert_reward_body_commitment(
        reward: &arc_types::Transaction,
        expected_job_id: Hash256,
        expected_recovery: &arc_state::recovery::RecoveryContext,
    ) {
        let arc_types::TxBody::CommunityInferenceReward(body) = &reward.body else {
            panic!("expected CommunityInferenceReward transaction");
        };
        assert_eq!(body.job_id, expected_job_id);
        assert_eq!(
            body.job_id,
            CommunityInferenceRewardBody::derive_job_id(
                &body.coordinator,
                &body.assignment_epoch,
                body.job_nonce,
                &body.model_id,
                &body.input_hash,
                body.max_tokens,
            )
        );
        assert_eq!(body.recovery_epoch, expected_recovery.recovery_epoch);
        assert_eq!(body.validator_set_id, expected_recovery.validator_set_id);
        assert_eq!(body.transaction_domain, expected_recovery.domain_hash());
    }

    fn assert_settled_reward_receipt(
        state: &arc_state::StateDB,
        reward: &arc_types::Transaction,
        coordinator: Hash256,
    ) {
        let arc_types::TxBody::CommunityInferenceReward(body) = &reward.body else {
            panic!("expected CommunityInferenceReward transaction");
        };
        let height_before = state.height();
        let (block, receipts) = state
            .execute_block(std::slice::from_ref(reward), coordinator)
            .expect("valid 5-of-6 community inference reward block must execute");
        assert_eq!(block.header.height, height_before + 1);
        assert_eq!(state.height(), height_before + 1);
        assert_eq!(receipts.len(), 1);
        assert!(receipts[0].success);
        assert_eq!(receipts[0].tx_hash, reward.hash);
        assert_eq!(receipts[0].block_height, block.header.height);
        assert_eq!(receipts[0].block_hash, block.hash);
        assert_eq!(receipts[0].index, 0);

        let stored = state
            .get_receipt(&reward.hash.0)
            .expect("mined reward receipt must be persisted in StateDB");
        assert!(stored.success);
        assert_eq!(stored.tx_hash, reward.hash);
        assert_eq!(stored.block_height, block.header.height);
        assert_eq!(stored.block_hash, block.hash);

        let job_marker =
            CommunityInferenceRewardBody::v3_marker_address(&body.chain_domain, &body.job_id);
        let stored_job_marker = state
            .get_account(&job_marker)
            .expect("settled reward must persist v3 job marker");
        assert_eq!(stored_job_marker.nonce, 1);
        assert_eq!(stored_job_marker.code_hash, body.worker);
        assert_eq!(stored_job_marker.storage_root, body.output_hash);

        let cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
            &body.chain_domain,
            &body.worker,
            &body.worker_certificate.attestation_hash,
        );
        let stored_cert_marker = state
            .get_account(&cert_marker)
            .expect("settled reward must persist v3 certificate marker");
        assert_eq!(stored_cert_marker.nonce, 1);
        assert_eq!(stored_cert_marker.code_hash, body.worker);
        assert_eq!(stored_cert_marker.storage_root, body.job_id);
    }

    fn assert_rejected_reward_block(
        state: &arc_state::StateDB,
        reward: &arc_types::Transaction,
        coordinator: Hash256,
        expected_reason: &str,
    ) {
        let arc_types::TxBody::CommunityInferenceReward(body) = &reward.body else {
            panic!("expected CommunityInferenceReward transaction");
        };
        let height_before = state.height();
        let error = state
            .execute_block(std::slice::from_ref(reward), coordinator)
            .expect_err("invalid community inference reward must be rejected");
        let reason = error.to_string();
        assert!(
            reason.contains(expected_reason),
            "expected rejection containing {expected_reason:?}, got {reason:?}"
        );
        assert_eq!(state.height(), height_before);
        assert!(state.get_receipt(&reward.hash.0).is_none());
        let job_marker =
            CommunityInferenceRewardBody::v3_marker_address(&body.chain_domain, &body.job_id);
        assert!(state.get_account(&job_marker).is_none());
    }

    #[test]
    fn whole_worker_restart_durable_nonce_settles_and_rejects_replay() {
        let (validators, state, temp_root) = recovered_six_validator_state();
        let fixture = RecoveredFixture {
            validators,
            state,
            _temp_dir: TempDirCleanup(temp_root),
        };
        let state = &fixture.state;
        let validators = &fixture.validators;

        assert_eq!(validators.len(), 6);
        assert_eq!(state.active_validators().len(), 6);
        assert_eq!(state.active_protocol_version().major, 3);
        assert_eq!(state.community_rewards_v1_activation_height(), Some(0));

        let recovery = state
            .recovery_context()
            .expect("recovered fixture must have an active recovery context");
        assert_eq!(recovery.recovery_epoch, 7);
        assert_eq!(recovery.validator_set_id, 9);
        let tx_domain = recovery.domain_hash();
        assert_ne!(tx_domain, Hash256::ZERO);
        assert_eq!(state.transaction_domain_hash(), Some(tx_domain));
        let wrong_domain = arc_crypto::hash_bytes(b"wrong-recovery-transaction-domain");
        assert_ne!(wrong_domain, tx_domain);

        let coordinator = validators[0].address();
        let worker = arc_crypto::KeyPair::generate_ed25519();
        let worker_addr = worker.address();
        let worker_id = format!("0x{}", worker_addr.to_hex());
        assert_eq!(state.get_validator_stake(&worker_addr).unwrap_or(0), 0);
        assert!(!state.is_validator(&worker_addr));

        let treasury = inference_reward_treasury_address();
        let reward_amount = arc_types::economics::INFERENCE_ATTESTATION_REWARD;
        let initial_treasury = reward_amount * 3;
        let mut treasury_account = state
            .get_account(&treasury)
            .expect("recovered fixture must fund reward treasury");
        assert_eq!(treasury_account.balance, reward_amount * 2);
        treasury_account.balance = initial_treasury;
        state.update_account(&treasury, treasury_account);
        assert_account_state(state, worker_addr, treasury, 0, initial_treasury);

        let model_id = arc_crypto::hash_bytes(b"whole-worker-restart-replay-model");
        let prompt = "ARC whole-worker restart certificate replay regression";
        let input_hash = arc_crypto::hash_bytes(prompt.as_bytes());
        let output_hash = arc_crypto::hash_bytes(b"canonical-deterministic-output");
        let assignment_epoch = arc_crypto::hash_bytes(b"worker-attestation-nonce-epoch");
        let max_tokens = 16u32;
        let chain_domain = CommunityInferenceRewardBody::expected_chain_domain();
        let job_spec =
            |job_nonce: u64, transaction_domain: Hash256, approver_count: usize| RewardJobSpec {
                assignment_epoch,
                job_nonce,
                recovery_epoch: recovery.recovery_epoch,
                validator_set_id: recovery.validator_set_id,
                transaction_domain,
                max_tokens,
                approver_count,
            };

        let (legacy_attestation, legacy_hex) =
            build_legacy_zero_nonce_attestation(&worker, model_id, prompt, output_hash, tx_domain);
        assert_eq!(legacy_attestation.nonce, 0);
        let legacy_job_id = CommunityInferenceRewardBody::derive_job_id(
            &coordinator,
            &assignment_epoch,
            1,
            &model_id,
            &input_hash,
            max_tokens,
        );
        let legacy_work_item =
            build_work_item(legacy_job_id, prompt, max_tokens, model_id, tx_domain);
        let decoded_legacy = coordinator_verify_attestation_hex(
            &legacy_hex,
            &worker_id,
            &legacy_work_item,
            output_hash,
            tx_domain,
        );
        assert_eq!(decoded_legacy.hash, legacy_attestation.hash);
        assert_eq!(decoded_legacy.nonce, 0);
        assert_eq!(
            bincode::serialize(&decoded_legacy).unwrap(),
            bincode::serialize(&legacy_attestation).unwrap()
        );

        let (reward_1_job_id, reward_1) = build_reward_tx(
            state,
            validators,
            &decoded_legacy,
            &job_spec(1, tx_domain, 5),
        );
        assert_eq!(reward_1_job_id, legacy_job_id);
        assert_reward_body_commitment(&reward_1, legacy_job_id, &recovery);
        assert_settled_reward_receipt(state, &reward_1, coordinator);
        assert_account_state(
            state,
            worker_addr,
            treasury,
            reward_amount,
            initial_treasury - reward_amount,
        );

        let (legacy_replay_job_id, legacy_replay_tx) = build_reward_tx(
            state,
            validators,
            &decoded_legacy,
            &job_spec(2, tx_domain, 5),
        );
        assert_ne!(legacy_replay_job_id, legacy_job_id);
        assert_reward_body_commitment(&legacy_replay_tx, legacy_replay_job_id, &recovery);
        let legacy_reason = format!(
            "community inference reward: worker certificate {} already paid",
            decoded_legacy.hash.to_hex()
        );
        assert_rejected_reward_block(state, &legacy_replay_tx, coordinator, &legacy_reason);
        assert_account_state(
            state,
            worker_addr,
            treasury,
            reward_amount,
            initial_treasury - reward_amount,
        );

        let worker_data_dir = tempfile::tempdir().unwrap();
        let mut store =
            WorkerAttestationNonceStore::open(worker_data_dir.path(), worker_addr).unwrap();
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE);

        let first_durable = reserve_and_sign_community_attestation(
            &mut store,
            &worker,
            model_id,
            prompt,
            output_hash,
            Some(tx_domain),
        )
        .unwrap();
        assert_eq!(first_durable.nonce, DURABLE_ATTESTATION_NONCE_BASE);
        assert_eq!(
            first_durable.transaction.nonce,
            DURABLE_ATTESTATION_NONCE_BASE
        );
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE + 1);
        assert_ne!(first_durable.transaction.hash, decoded_legacy.hash);

        let first_job_id = CommunityInferenceRewardBody::derive_job_id(
            &coordinator,
            &assignment_epoch,
            3,
            &model_id,
            &input_hash,
            max_tokens,
        );
        let first_work_item =
            build_work_item(first_job_id, prompt, max_tokens, model_id, tx_domain);
        let decoded_first = coordinator_verify_attestation_hex(
            &first_durable.signed_attestation_hex,
            &worker_id,
            &first_work_item,
            output_hash,
            tx_domain,
        );
        assert_eq!(decoded_first.hash, first_durable.transaction.hash);
        assert_eq!(decoded_first.nonce, DURABLE_ATTESTATION_NONCE_BASE);
        assert_eq!(
            bincode::serialize(&decoded_first).unwrap(),
            bincode::serialize(&first_durable.transaction).unwrap()
        );

        let (reward_2_job_id, reward_2) = build_reward_tx(
            state,
            validators,
            &decoded_first,
            &job_spec(3, tx_domain, 5),
        );
        assert_eq!(reward_2_job_id, first_job_id);
        assert_reward_body_commitment(&reward_2, first_job_id, &recovery);
        assert_settled_reward_receipt(state, &reward_2, coordinator);
        assert_account_state(
            state,
            worker_addr,
            treasury,
            reward_amount * 2,
            initial_treasury - reward_amount * 2,
        );

        drop(store);
        assert_eq!(worker_nonce(state, worker_addr), 0);

        let mut restarted_store =
            WorkerAttestationNonceStore::open(worker_data_dir.path(), worker_addr).unwrap();
        assert_eq!(
            restarted_store.next_nonce(),
            DURABLE_ATTESTATION_NONCE_BASE + 1
        );
        let second_durable = reserve_and_sign_community_attestation(
            &mut restarted_store,
            &worker,
            model_id,
            prompt,
            output_hash,
            Some(tx_domain),
        )
        .unwrap();
        assert_eq!(second_durable.nonce, DURABLE_ATTESTATION_NONCE_BASE + 1);
        assert_eq!(
            second_durable.transaction.nonce,
            DURABLE_ATTESTATION_NONCE_BASE + 1
        );
        assert_eq!(
            restarted_store.next_nonce(),
            DURABLE_ATTESTATION_NONCE_BASE + 2
        );
        assert_ne!(second_durable.transaction.hash, decoded_legacy.hash);
        assert_ne!(second_durable.transaction.hash, decoded_first.hash);

        let wrong_domain_decode_err = decode_and_verify_worker_attestation_in_domain(
            &second_durable.signed_attestation_hex,
            &worker_id,
            Some(wrong_domain),
        )
        .expect_err("coordinator must reject worker certificate under wrong recovery domain");
        assert!(
            wrong_domain_decode_err.contains("signature verify failed"),
            "{wrong_domain_decode_err}"
        );
        let missing_domain_decode_err = decode_and_verify_worker_attestation_in_domain(
            &second_durable.signed_attestation_hex,
            &worker_id,
            None,
        )
        .expect_err("coordinator must reject domain-bound certificate when domain is omitted");
        assert!(
            missing_domain_decode_err.contains("signature verify failed"),
            "{missing_domain_decode_err}"
        );

        let second_job_id = CommunityInferenceRewardBody::derive_job_id(
            &coordinator,
            &assignment_epoch,
            7,
            &model_id,
            &input_hash,
            max_tokens,
        );
        let second_work_item =
            build_work_item(second_job_id, prompt, max_tokens, model_id, tx_domain);
        let decoded_second = coordinator_verify_attestation_hex(
            &second_durable.signed_attestation_hex,
            &worker_id,
            &second_work_item,
            output_hash,
            tx_domain,
        );
        assert_eq!(decoded_second.hash, second_durable.transaction.hash);
        assert_eq!(decoded_second.nonce, DURABLE_ATTESTATION_NONCE_BASE + 1);
        assert_eq!(
            bincode::serialize(&decoded_second).unwrap(),
            bincode::serialize(&second_durable.transaction).unwrap()
        );

        let wrong_domain_dir = tempfile::tempdir().unwrap();
        let mut wrong_domain_store =
            WorkerAttestationNonceStore::open(wrong_domain_dir.path(), worker_addr).unwrap();
        let wrong_domain_cert = reserve_and_sign_community_attestation(
            &mut wrong_domain_store,
            &worker,
            model_id,
            prompt,
            output_hash,
            Some(wrong_domain),
        )
        .unwrap();
        drop(wrong_domain_store);
        let wrong_domain_cert_decode_err = decode_and_verify_worker_attestation_in_domain(
            &wrong_domain_cert.signed_attestation_hex,
            &worker_id,
            Some(tx_domain),
        )
        .expect_err("coordinator must reject certificate signed under another recovery domain");
        assert!(
            wrong_domain_cert_decode_err.contains("signature verify failed"),
            "{wrong_domain_cert_decode_err}"
        );
        let (wrong_cert_job_id, wrong_cert_reward) = build_reward_tx(
            state,
            validators,
            &wrong_domain_cert.transaction,
            &job_spec(4, tx_domain, 5),
        );
        assert_reward_body_commitment(&wrong_cert_reward, wrong_cert_job_id, &recovery);
        assert_rejected_reward_block(
            state,
            &wrong_cert_reward,
            coordinator,
            "community inference reward: invalid worker certificate signature",
        );
        assert_account_state(
            state,
            worker_addr,
            treasury,
            reward_amount * 2,
            initial_treasury - reward_amount * 2,
        );

        let second_cert_marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
            &chain_domain,
            &worker_addr,
            &decoded_second.hash,
        );
        let (four_of_six_job_id, four_of_six_reward) = build_reward_tx(
            state,
            validators,
            &decoded_second,
            &job_spec(5, tx_domain, 4),
        );
        assert_reward_body_commitment(&four_of_six_reward, four_of_six_job_id, &recovery);
        assert_rejected_reward_block(
            state,
            &four_of_six_reward,
            coordinator,
            "insufficient validator approval identities: have 4, need 5 of 6 active validators",
        );
        assert!(state.get_account(&second_cert_marker).is_none());
        assert_account_state(
            state,
            worker_addr,
            treasury,
            reward_amount * 2,
            initial_treasury - reward_amount * 2,
        );

        let (_, wrong_body_domain_reward) = build_reward_tx(
            state,
            validators,
            &decoded_second,
            &job_spec(6, wrong_domain, 5),
        );
        assert_rejected_reward_block(
            state,
            &wrong_body_domain_reward,
            coordinator,
            "recovery epoch, validator-set ID, or transaction domain does not match active state",
        );
        assert!(state.get_account(&second_cert_marker).is_none());
        assert_account_state(
            state,
            worker_addr,
            treasury,
            reward_amount * 2,
            initial_treasury - reward_amount * 2,
        );

        let (reward_3_job_id, reward_3) = build_reward_tx(
            state,
            validators,
            &decoded_second,
            &job_spec(7, tx_domain, 5),
        );
        assert_eq!(reward_3_job_id, second_job_id);
        assert_reward_body_commitment(&reward_3, second_job_id, &recovery);
        assert_settled_reward_receipt(state, &reward_3, coordinator);
        assert_account_state(state, worker_addr, treasury, reward_amount * 3, 0);
        assert_eq!(
            initial_treasury - treasury_balance(state, treasury),
            reward_amount * 3
        );

        let (first_replay_job_id, first_replay_tx) = build_reward_tx(
            state,
            validators,
            &decoded_first,
            &job_spec(8, tx_domain, 5),
        );
        assert_reward_body_commitment(&first_replay_tx, first_replay_job_id, &recovery);
        let first_reason = format!(
            "community inference reward: worker certificate {} already paid",
            decoded_first.hash.to_hex()
        );
        assert_rejected_reward_block(state, &first_replay_tx, coordinator, &first_reason);

        let (second_replay_job_id, second_replay_tx) = build_reward_tx(
            state,
            validators,
            &decoded_second,
            &job_spec(9, tx_domain, 5),
        );
        assert_reward_body_commitment(&second_replay_tx, second_replay_job_id, &recovery);
        let second_reason = format!(
            "community inference reward: worker certificate {} already paid",
            decoded_second.hash.to_hex()
        );
        assert_rejected_reward_block(state, &second_replay_tx, coordinator, &second_reason);

        let distinct_certs =
            HashSet::from([decoded_legacy.hash, decoded_first.hash, decoded_second.hash]);
        assert_eq!(distinct_certs.len(), 3);

        let distinct_jobs = HashSet::from([reward_1_job_id, reward_2_job_id, reward_3_job_id]);
        assert_eq!(distinct_jobs.len(), 3);

        for cert_hash in &distinct_certs {
            let marker = CommunityInferenceRewardBody::v3_certificate_marker_address(
                &chain_domain,
                &worker_addr,
                cert_hash,
            );
            assert!(state.get_account(&marker).is_some());
        }
        assert_account_state(state, worker_addr, treasury, reward_amount * 3, 0);
        assert_eq!(
            initial_treasury - treasury_balance(state, treasury),
            reward_amount * 3
        );
        drop(restarted_store);
    }
}
