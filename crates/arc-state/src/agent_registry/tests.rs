use super::*;
use arc_crypto::KeyPair;
use arc_types::TxType;

pub(crate) fn settle_actual_reward(
    state: &StateDB,
    worker: &KeyPair,
    job_id: [u8; 32],
    output: [u8; 32],
) {
    let before = supply(state);
    apply(state, worker, registration("test-agent", 2000));
    let mut tx = metering(
        state,
        worker,
        worker,
        job_id,
        100,
        AgentCallPayment::Caller,
        None,
    );
    if let TxBody::AgentRegistry(AgentRegistryBody {
        operation: AgentOperation::MeterAgentCall { output_hash, .. },
        ..
    }) = &mut tx.body
    {
        *output_hash = output;
    }
    let hash = worker_authorization_hash(&tx, state.transaction_domain_hash().as_ref()).unwrap();
    if let TxBody::AgentRegistry(AgentRegistryBody {
        operation:
            AgentOperation::MeterAgentCall {
                worker_authorization,
                ..
            },
        ..
    }) = &mut tx.body
    {
        *worker_authorization = Some(worker.sign(&hash).unwrap());
    }
    state.sign_transaction(&mut tx, worker).unwrap();
    apply_meter(state, tx);
    assert_eq!(record(state).public_calls_total, 1);
    assert_eq!(
        record(state).fuel_balance_units,
        u128::from(MIN_AGENT_DEPOSIT) + 15
    );
    assert_eq!(supply(state), before);
}

#[test]
fn external_transfers_cannot_poison_registry_accounts_and_unsigned_calls_fail() {
    let (state, owner, _, _) = fixture();
    let target = agent_record_address(&agent_id("test-agent"));
    let mut transfer = Transaction::new_transfer(owner.address(), target, 1, 0);
    transfer.sign(&owner).unwrap();
    let root = state.get_state_root();
    assert!(state.execute_tx(&transfer).is_err());
    assert!(
        state
            .execute_block_gpu_verified(std::slice::from_ref(&transfer), owner.address())
            .is_err()
    );
    assert!(
        state
            .execute_block_parallel(std::slice::from_ref(&transfer), owner.address())
            .is_err()
    );
    assert!(
        state
            .execute_block_stm(std::slice::from_ref(&transfer), owner.address())
            .is_err()
    );
    assert_eq!(state.height(), 0);
    assert_eq!(state.get_state_root(), root);
    let mut unsigned = transaction(&state, &owner, registration("test-agent", 2000));
    unsigned.signature = Signature::null();
    unsigned.sig_verified = true;
    assert_rejected(&state, &unsigned);
}

fn fixture() -> (StateDB, KeyPair, KeyPair, KeyPair) {
    let owner = KeyPair::generate_ml_dsa();
    let caller = KeyPair::generate_ml_dsa();
    let worker = KeyPair::generate_ml_dsa();
    let state = StateDB::with_genesis(&[
        (owner.address(), 100 * MIN_AGENT_DEPOSIT),
        (caller.address(), 100 * MIN_AGENT_DEPOSIT),
        (worker.address(), 100 * MIN_AGENT_DEPOSIT),
    ]);
    (state, owner, caller, worker)
}

fn transaction(state: &StateDB, key: &KeyPair, operation: AgentOperation) -> Transaction {
    let nonce = state
        .get_account(&key.address())
        .map_or(0, |account| account.nonce);
    let mut tx = Transaction::new_transfer(key.address(), key.address(), 0, nonce);
    tx.tx_type = TxType::AgentRegistry;
    tx.body = TxBody::AgentRegistry(AgentRegistryBody {
        chain_domain: agent_registry_domain(),
        operation,
    });
    tx.fee = 1;
    tx.gas_limit = AGENT_REGISTRY_GAS;
    state.sign_transaction(&mut tx, key).unwrap();
    tx
}

fn apply(state: &StateDB, key: &KeyPair, operation: AgentOperation) {
    let tx = transaction(state, key, operation);
    state.validate_agent_registry_transaction(&tx).unwrap();
    let (_, receipts) = state.execute_block_verified(&[tx], key.address()).unwrap();
    assert!(receipts[0].success, "{:?}", receipts[0].logs);
}

fn registration(slug: &str, markup: u16) -> AgentOperation {
    AgentOperation::RegisterAgent {
        slug: slug.into(),
        manifest_hash: [1; 32],
        memory_root: [2; 32],
        fuel_deposit: MIN_AGENT_DEPOSIT,
        public_markup_bps: markup,
    }
}

fn record(state: &StateDB) -> AgentRecord {
    state
        .agent_record(&agent_id("test-agent"))
        .unwrap()
        .unwrap()
}

fn supply(state: &StateDB) -> u128 {
    let wallets: u128 = state
        .accounts
        .iter()
        .map(|entry| u128::from(entry.balance) + u128::from(entry.staked_balance))
        .sum();
    let fuel: u128 = state
        .agent_registry_page(None, 100)
        .unwrap()
        .agents
        .iter()
        .map(|agent| agent.fuel_balance_units)
        .sum();
    wallets + fuel
}

fn assert_rejected(state: &StateDB, tx: &Transaction) {
    let before = state.get_state_root();
    let before_storage = bincode::serialize(&state.export_durable_snapshot().storage).unwrap();
    let sequence = state.wal.sequence();
    assert!(state.validate_agent_registry_transaction(tx).is_err());
    assert!(state.execute_tx(tx).is_err());
    assert_eq!(state.get_state_root(), before);
    assert_eq!(
        bincode::serialize(&state.export_durable_snapshot().storage).unwrap(),
        before_storage
    );
    assert_eq!(state.wal.sequence(), sequence);
}

fn install_job_marker(state: &StateDB, worker: &KeyPair, number: u8) -> [u8; 32] {
    use arc_types::transaction::CommunityInferenceRewardBody;
    let job = [number; 32];
    let address = CommunityInferenceRewardBody::v3_marker_address(
        &CommunityInferenceRewardBody::expected_chain_domain(),
        &Hash256(job),
    );
    let mut marker = Account::new(address, 0);
    marker.nonce = 1;
    marker.code_hash = worker.address();
    marker.storage_root = Hash256([9; 32]);
    state.apply_wal_op(&WalOp::SetAccount(address, marker));
    job
}

fn metering(
    state: &StateDB,
    payer: &KeyPair,
    worker: &KeyPair,
    job: [u8; 32],
    amount: u64,
    payment: AgentCallPayment,
    checkpoint: Option<[u8; 32]>,
) -> Transaction {
    let agent = record(state);
    let mut tx = transaction(
        state,
        payer,
        AgentOperation::MeterAgentCall {
            agent_id: agent.agent_id,
            expected_version: agent.version,
            job_id: job,
            worker: worker.address().0,
            creator: agent.creator,
            output_hash: [9; 32],
            worker_fee_units: amount,
            payment,
            checkpoint_root: checkpoint,
            worker_authorization: None,
        },
    );
    let hash = worker_authorization_hash(&tx, state.transaction_domain_hash().as_ref()).unwrap();
    if let TxBody::AgentRegistry(AgentRegistryBody {
        operation:
            AgentOperation::MeterAgentCall {
                worker_authorization,
                ..
            },
        ..
    }) = &mut tx.body
    {
        *worker_authorization = Some(worker.sign(&hash).unwrap());
    }
    state.sign_transaction(&mut tx, payer).unwrap();
    tx
}

fn apply_meter(state: &StateDB, tx: Transaction) {
    state.validate_agent_registry_transaction(&tx).unwrap();
    let producer = tx.from;
    let (_, receipts) = state.execute_block_verified(&[tx], producer).unwrap();
    assert!(receipts[0].success);
}

#[test]
fn registration_commits_compact_owner_hash_and_unique_canonical_slug() {
    let (state, owner, other, _) = fixture();
    let total = supply(&state);
    apply(
        &state,
        &owner,
        registration("test-agent", DEFAULT_AGENT_MARKUP_BPS),
    );
    let agent = record(&state);
    assert_eq!(agent.owner_pubkey_hash, Some(owner.address().0));
    assert_eq!(agent.uri(), "arc://test-agent");
    assert_eq!(agent.version, 1);
    assert_eq!(agent.status, AgentStatus::Alive);
    assert_eq!(
        bincode::serialize(&agent).unwrap().len(),
        207 + agent.slug.len()
    );
    assert_eq!(supply(&state), total);
    for operation in [
        registration("test-agent", 2000),
        registration("UPPER", 2000),
        registration("ab", 2000),
        registration("arc://name", 2000),
        registration(&"a".repeat(41), 2000),
        registration("name", 10_001),
    ] {
        assert_rejected(&state, &transaction(&state, &other, operation));
    }
    let mut operation = registration("underfunded", 2000);
    if let AgentOperation::RegisterAgent { fuel_deposit, .. } = &mut operation {
        *fuel_deposit = MIN_AGENT_DEPOSIT - 1;
    }
    assert_rejected(&state, &transaction(&state, &owner, operation));
}

#[test]
fn manifest_updates_are_versioned_owner_only_and_renounce_is_permanent() {
    let (state, owner, other, _) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let update = AgentOperation::UpdateAgentManifest {
        agent_id: agent_id("test-agent"),
        expected_version: 1,
        manifest_hash: [3; 32],
    };
    assert_rejected(&state, &transaction(&state, &other, update.clone()));
    apply(&state, &owner, update.clone());
    assert_eq!(record(&state).version, 2);
    assert_rejected(&state, &transaction(&state, &owner, update));
    apply(
        &state,
        &owner,
        AgentOperation::RenounceAgentOwner {
            agent_id: agent_id("test-agent"),
            expected_version: 2,
        },
    );
    assert_eq!(record(&state).owner_pubkey_hash, None);
    assert_eq!(record(&state).creator, owner.address().0);
    for operation in [
        AgentOperation::UpdateAgentManifest {
            agent_id: agent_id("test-agent"),
            expected_version: 2,
            manifest_hash: [4; 32],
        },
        AgentOperation::RenounceAgentOwner {
            agent_id: agent_id("test-agent"),
            expected_version: 2,
        },
        AgentOperation::SetAgentPaused {
            agent_id: agent_id("test-agent"),
            paused: true,
        },
    ] {
        assert_rejected(&state, &transaction(&state, &owner, operation));
    }
    apply(
        &state,
        &other,
        AgentOperation::FundAgentFuel {
            agent_id: agent_id("test-agent"),
            amount: 1,
        },
    );
    assert_eq!(record(&state).manifest_hash, [3; 32]);
}

#[test]
fn public_payment_conserves_supply_refills_fuel_and_replays_fail() {
    let (state, owner, caller, worker) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let job = install_job_marker(&state, &worker, 3);
    let total = supply(&state);
    let worker_before = state.get_account(&worker.address()).unwrap().balance;
    let owner_before = state.get_account(&owner.address()).unwrap().balance;
    let caller_before = state.get_account(&caller.address()).unwrap().balance;
    let tx = metering(
        &state,
        &caller,
        &worker,
        job,
        100,
        AgentCallPayment::Caller,
        None,
    );
    apply_meter(&state, tx.clone());
    assert_eq!(
        state.get_account(&worker.address()).unwrap().balance,
        worker_before + 100
    );
    assert_eq!(
        state.get_account(&owner.address()).unwrap().balance,
        owner_before + 5
    );
    assert_eq!(
        state.get_account(&caller.address()).unwrap().balance,
        caller_before - 121
    );
    assert_eq!(
        record(&state).fuel_balance_units,
        u128::from(MIN_AGENT_DEPOSIT) + 15
    );
    assert_eq!(record(&state).public_calls_total, 1);
    assert_eq!(supply(&state), total);
    assert_rejected(&state, &tx);
    assert_rejected(
        &state,
        &metering(
            &state,
            &caller,
            &worker,
            job,
            100,
            AgentCallPayment::Caller,
            None,
        ),
    );
}

#[test]
fn empty_tank_hibernates_preserves_memory_and_any_pq_sender_can_wake_it() {
    let (state, owner, caller, worker) = fixture();
    apply(&state, &owner, registration("test-agent", 0));
    let job = install_job_marker(&state, &worker, 4);
    assert_rejected(
        &state,
        &metering(
            &state,
            &caller,
            &worker,
            job,
            MIN_AGENT_DEPOSIT,
            AgentCallPayment::OwnerFuel,
            None,
        ),
    );
    apply_meter(
        &state,
        metering(
            &state,
            &owner,
            &worker,
            job,
            MIN_AGENT_DEPOSIT,
            AgentCallPayment::OwnerFuel,
            None,
        ),
    );
    assert_eq!(record(&state).fuel_balance_units, 0);
    assert_eq!(record(&state).status, AgentStatus::Hibernating);
    assert_eq!(record(&state).memory_root, [2; 32]);
    apply(
        &state,
        &caller,
        AgentOperation::FundAgentFuel {
            agent_id: agent_id("test-agent"),
            amount: MIN_AGENT_DEPOSIT - 1,
        },
    );
    assert_eq!(record(&state).status, AgentStatus::Hibernating);
    apply(
        &state,
        &caller,
        AgentOperation::FundAgentFuel {
            agent_id: agent_id("test-agent"),
            amount: 1,
        },
    );
    assert_eq!(record(&state).status, AgentStatus::Alive);
    apply(
        &state,
        &owner,
        AgentOperation::SetAgentPaused {
            agent_id: agent_id("test-agent"),
            paused: true,
        },
    );
    apply(
        &state,
        &caller,
        AgentOperation::FundAgentFuel {
            agent_id: agent_id("test-agent"),
            amount: 1,
        },
    );
    assert_eq!(record(&state).status, AgentStatus::Paused);
}

#[test]
fn worker_checkpoint_is_owner_authorized_exact_one_use_and_survives_renounce() {
    let (state, owner, caller, worker) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let job = install_job_marker(&state, &worker, 5);
    assert_rejected(
        &state,
        &metering(
            &state,
            &caller,
            &worker,
            job,
            100,
            AgentCallPayment::Caller,
            Some([7; 32]),
        ),
    );
    apply_meter(
        &state,
        metering(
            &state,
            &owner,
            &worker,
            job,
            100,
            AgentCallPayment::Caller,
            Some([7; 32]),
        ),
    );
    apply(
        &state,
        &owner,
        AgentOperation::RenounceAgentOwner {
            agent_id: agent_id("test-agent"),
            expected_version: 1,
        },
    );
    let checkpoint = AgentOperation::CheckpointMemoryRoot {
        agent_id: agent_id("test-agent"),
        expected_version: 1,
        previous_root: [2; 32],
        memory_root: [7; 32],
        authorized_job_id: Some(job),
    };
    assert_rejected(&state, &transaction(&state, &caller, checkpoint.clone()));
    let mut wrong = checkpoint.clone();
    if let AgentOperation::CheckpointMemoryRoot { memory_root, .. } = &mut wrong {
        *memory_root = [8; 32];
    }
    assert_rejected(&state, &transaction(&state, &worker, wrong));
    apply(&state, &worker, checkpoint.clone());
    assert_eq!(record(&state).memory_root, [7; 32]);
    assert_eq!(record(&state).manifest_hash, [1; 32]);
    assert_rejected(&state, &transaction(&state, &worker, checkpoint));
}

#[test]
fn owner_checkpoints_compare_previous_root_and_manifest_version() {
    let (state, owner, _, _) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let checkpoint = AgentOperation::CheckpointMemoryRoot {
        agent_id: agent_id("test-agent"),
        expected_version: 1,
        previous_root: [2; 32],
        memory_root: [5; 32],
        authorized_job_id: None,
    };
    apply(&state, &owner, checkpoint.clone());
    assert_rejected(&state, &transaction(&state, &owner, checkpoint));
    assert_eq!(record(&state).memory_root, [5; 32]);
}

#[test]
fn cached_verification_cannot_bypass_signature_body_domain_or_nonce_checks() {
    let (state, owner, _, _) = fixture();
    let original = transaction(&state, &owner, registration("test-agent", 2000));
    let mut changed = original.clone();
    changed.sig_verified = true;
    changed.fee += 1;
    assert_rejected(&state, &changed);
    let mut wrong_domain = original.clone();
    if let TxBody::AgentRegistry(body) = &mut wrong_domain.body {
        body.chain_domain = [0; 32];
    }
    state.sign_transaction(&mut wrong_domain, &owner).unwrap();
    assert_rejected(&state, &wrong_domain);
    let mut wrong_type = original.clone();
    wrong_type.tx_type = TxType::RegisterAgent;
    assert_rejected(&state, &wrong_type);
    let mut short_key = original.clone();
    if let Signature::MlDsa65 { public_key, .. } = &mut short_key.signature {
        public_key.truncate(32);
    }
    assert_rejected(&state, &short_key);
    let mut wrong_nonce = original;
    wrong_nonce.nonce += 1;
    state.sign_transaction(&mut wrong_nonce, &owner).unwrap();
    assert_rejected(&state, &wrong_nonce);
}

#[test]
fn metering_requires_finalized_matching_job_and_both_parties_signed_terms() {
    let (state, owner, caller, worker) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let job = [6; 32];
    assert_rejected(
        &state,
        &metering(
            &state,
            &caller,
            &worker,
            job,
            100,
            AgentCallPayment::Caller,
            None,
        ),
    );
    install_job_marker(&state, &worker, 6);
    for field in 0..5 {
        let mut tx = metering(
            &state,
            &caller,
            &worker,
            job,
            100,
            AgentCallPayment::Caller,
            None,
        );
        if let TxBody::AgentRegistry(AgentRegistryBody {
            operation:
                AgentOperation::MeterAgentCall {
                    creator,
                    output_hash,
                    worker_fee_units,
                    worker_authorization,
                    agent_id,
                    ..
                },
            ..
        }) = &mut tx.body
        {
            match field {
                0 => *creator = caller.address().0,
                1 => *output_hash = [0; 32],
                2 => *worker_fee_units += 1,
                3 => *worker_authorization = None,
                _ => *agent_id = [0; 32],
            }
        }
        state.sign_transaction(&mut tx, &caller).unwrap();
        assert_rejected(&state, &tx);
    }
}

#[test]
fn aliased_payer_worker_creator_conserves_funds() {
    let (state, owner, _, _) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let job = install_job_marker(&state, &owner, 7);
    let total = supply(&state);
    let before = state.get_account(&owner.address()).unwrap().balance;
    apply_meter(
        &state,
        metering(
            &state,
            &owner,
            &owner,
            job,
            100,
            AgentCallPayment::Caller,
            None,
        ),
    );
    assert_eq!(
        state.get_account(&owner.address()).unwrap().balance,
        before - 16
    );
    assert_eq!(supply(&state), total);
}

#[test]
fn payout_overflow_and_fuel_overflow_leave_every_account_unchanged() {
    let (state, owner, caller, worker) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let job = install_job_marker(&state, &worker, 8);
    state.apply_wal_op(&WalOp::SetAccount(
        worker.address(),
        Account::new(worker.address(), u64::MAX),
    ));
    assert_rejected(
        &state,
        &metering(
            &state,
            &caller,
            &worker,
            job,
            100,
            AgentCallPayment::Caller,
            None,
        ),
    );
    let mut agent = record(&state);
    agent.fuel_balance_units = u128::MAX;
    let mut plan = Plan {
        state: &state,
        accounts: BTreeMap::new(),
        storage: Vec::new(),
    };
    plan.metadata(agent_record_address(&agent.agent_id), record_kind(), &agent)
        .unwrap();
    state.apply_wal_op(&WalOp::AgentRegistryTransition(Box::new(
        AgentRegistryTransition {
            accounts: plan
                .accounts
                .into_iter()
                .map(|(key, value)| (Hash256(key), value))
                .collect(),
            storage: plan.storage,
        },
    )));
    assert_rejected(
        &state,
        &transaction(
            &state,
            &caller,
            AgentOperation::FundAgentFuel {
                agent_id: agent.agent_id,
                amount: 1,
            },
        ),
    );
}

#[test]
fn fee_split_exhaustive_small_domain_and_integer_boundaries() {
    for markup in [0, 1, 1999, 2000, 9999, 10_000] {
        for worker in (1..=10_000).chain([u64::MAX / 2, u64::MAX - 1, u64::MAX]) {
            let expected_markup = u128::from(worker) * u128::from(markup) / 10_000;
            match split_agent_fee(worker, markup) {
                Some(split) => {
                    assert_eq!(
                        u128::from(split.total),
                        u128::from(worker) + expected_markup
                    );
                    assert_eq!(split.worker + split.fuel + split.creator, split.total);
                    assert_eq!(u128::from(split.fuel), expected_markup * 3 / 4);
                }
                None => assert!(u128::from(worker) + expected_markup > u128::from(u64::MAX)),
            }
        }
    }
    assert_eq!(
        split_agent_fee(100, 2000),
        Some(AgentFeeSplit {
            total: 120,
            worker: 100,
            fuel: 15,
            creator: 5
        })
    );
    assert!(split_agent_fee(0, 2000).is_none());
    assert!(split_agent_fee(1, 10_001).is_none());
}

#[test]
fn commitments_bind_manifest_boundaries_and_memory_order_and_length() {
    assert_ne!(
        manifest_commitment(b"ab", b"c", b"d"),
        manifest_commitment(b"a", b"bc", b"d")
    );
    let a = hash_bytes(b"memory chunk a").0;
    let b = hash_bytes(b"memory chunk b").0;
    assert_ne!(memory_root(&[a, b]), memory_root(&[b, a]));
    assert_ne!(memory_root(&[a, b, a]), memory_root(&[a, b, a, a]));
    assert_ne!(memory_root(&[]), memory_root(&[a]));
}

#[test]
fn registry_storage_is_rooted_restored_and_tampering_is_rejected() {
    let (state, owner, _, _) = fixture();
    let before = state.get_state_root();
    apply(&state, &owner, registration("test-agent", 2000));
    assert_ne!(state.get_state_root(), before);
    let payload = state.export_durable_snapshot();
    let restored = StateDB::new();
    restored.install_durable_snapshot(&payload);
    assert_eq!(record(&state), record(&restored));
    assert_eq!(state.get_state_root(), restored.get_state_root());
    let address = agent_record_address(&agent_id("test-agent"));
    let account = state.get_account(&address).unwrap();
    let bytes = state.get_storage(&address, &metadata_key()).unwrap();
    assert!(storage_row_committed(
        Some(&account),
        &address,
        &metadata_key(),
        &bytes
    ));
    let mut bad = bytes.clone();
    bad[0] ^= 1;
    assert!(!storage_row_committed(
        Some(&account),
        &address,
        &metadata_key(),
        &bad
    ));
    state.set_storage(&address, metadata_key(), bad);
    assert!(state.agent_record(&agent_id("test-agent")).is_err());
}

#[test]
fn wal_restart_preserves_registration_manifest_and_renunciation() {
    let directory = tempfile::tempdir().unwrap();
    let owner = KeyPair::generate_ml_dsa();
    let prefunded = [(owner.address(), 10 * MIN_AGENT_DEPOSIT)];
    let genesis = hash_bytes(b"agent-registry-wal-test");
    let state = StateDB::with_genesis_persistent(&prefunded, directory.path(), genesis).unwrap();
    apply(&state, &owner, registration("test-agent", 2000));
    apply(
        &state,
        &owner,
        AgentOperation::UpdateAgentManifest {
            agent_id: agent_id("test-agent"),
            expected_version: 1,
            manifest_hash: [4; 32],
        },
    );
    apply(
        &state,
        &owner,
        AgentOperation::RenounceAgentOwner {
            agent_id: agent_id("test-agent"),
            expected_version: 2,
        },
    );
    let expected = record(&state);
    let root = state.get_state_root();
    state.durable_wal_barrier().unwrap();
    drop(state);
    let recovered =
        StateDB::with_genesis_persistent(&prefunded, directory.path(), genesis).unwrap();
    assert_eq!(record(&recovered), expected);
    assert_eq!(recovered.get_state_root(), root);
}

#[test]
fn sequential_and_blockstm_transitions_match_and_access_sets_include_payees() {
    let (state, owner, caller, worker) = fixture();
    apply(&state, &owner, registration("test-agent", 2000));
    let job = install_job_marker(&state, &worker, 10);
    let other = StateDB::new();
    other.install_durable_snapshot(&state.export_durable_snapshot());
    let tx = metering(
        &state,
        &caller,
        &worker,
        job,
        100,
        AgentCallPayment::Caller,
        None,
    );
    let accesses = crate::block_stm::tx_access_set(&tx).accounts;
    for key in [
        owner.address(),
        caller.address(),
        worker.address(),
        v3_fee_treasury_address(),
        agent_record_address(&agent_id("test-agent")),
        agent_call_address(&job),
    ] {
        assert!(accesses.contains(&key.0));
    }
    let (_, first) = state
        .execute_block_verified_at(std::slice::from_ref(&tx), owner.address(), 42)
        .unwrap();
    let (_, second) = other
        .execute_block_blockstm_at(&[tx], owner.address(), 42, Hash256::ZERO)
        .unwrap();
    assert!(first[0].success && second[0].success);
    assert_eq!(state.get_state_root(), other.get_state_root());
    assert_eq!(record(&state), record(&other));
}

#[test]
fn recovery_domain_signatures_and_admission_are_enforced() {
    let (state, owner, _, _) = fixture();
    let legacy = transaction(&state, &owner, registration("test-agent", 2000));
    *state.recovery_context.write() = Some(crate::recovery::RecoveryContext::new(
        "0x415243",
        hash_bytes(b"registry-recovery"),
        2,
        1,
    ));
    assert_rejected(&state, &legacy);
    let tx = transaction(&state, &owner, registration("test-agent", 2000));
    state.validate_v3_transaction_admission(&tx).unwrap();
    state
        .validate_v3_dag_availability(std::slice::from_ref(&tx))
        .unwrap();
    let (_, receipts) = state
        .execute_block_verified(&[tx], owner.address())
        .unwrap();
    assert!(receipts[0].success);
}
