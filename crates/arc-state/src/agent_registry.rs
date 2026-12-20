use crate::{StateDB, StateError, WalOp, is_reserved_system_account, v3_fee_treasury_address};
use arc_crypto::{Hash256, Signature, hash_bytes};
use arc_types::agent_registry::*;
use arc_types::{Account, Transaction, TxBody};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRegistryTransition {
    pub accounts: Vec<(Hash256, Account)>,
    pub storage: Vec<(Hash256, Hash256, Vec<u8>)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AgentCallRecord {
    agent_id: [u8; 32],
    job_id: [u8; 32],
    worker: [u8; 32],
    version: u64,
    previous_root: [u8; 32],
    checkpoint_root: Option<[u8; 32]>,
    checkpoint_used: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentRegistryPage {
    pub agents: Vec<AgentRecord>,
    pub next_cursor: Option<String>,
}

fn fail(message: &str) -> StateError {
    StateError::ExecutionError(format!("agent registry: {message}"))
}

pub(crate) fn metadata_key() -> Hash256 {
    hash_bytes(b"ARC-agent-metadata-v1")
}

fn record_kind() -> Hash256 {
    hash_bytes(b"ARC-agent-record-v1")
}

fn call_kind() -> Hash256 {
    hash_bytes(b"ARC-agent-call-v1")
}

pub(crate) fn storage_row_committed(
    account: Option<&Account>,
    address: &Hash256,
    key: &Hash256,
    value: &[u8],
) -> bool {
    let Some(account) = account else {
        return false;
    };
    if !is_agent_registry_address(address)
        || *key != metadata_key()
        || account.address != *address
        || account.balance != 0
        || account.staked_balance != 0
        || account.storage_root != hash_bytes(value)
        || value.len() > MAX_AGENT_RECORD_BYTES
    {
        return false;
    }
    if account.code_hash == record_kind() {
        bincode::deserialize::<AgentRecord>(value).is_ok_and(|record| {
            valid_agent_slug(&record.slug)
                && record.agent_id == agent_id(&record.slug)
                && agent_record_address(&record.agent_id) == *address
                && record.public_markup_bps <= MAX_AGENT_MARKUP_BPS
        })
    } else if account.code_hash == call_kind() {
        bincode::deserialize::<AgentCallRecord>(value)
            .is_ok_and(|call| agent_call_address(&call.job_id) == *address)
    } else {
        false
    }
}

fn require_owner(record: &AgentRecord, signer: &[u8; 32]) -> Result<(), StateError> {
    if record.owner_pubkey_hash.as_ref() != Some(signer) {
        return Err(fail(
            "owner signature required; renounced ownership is irreversible",
        ));
    }
    Ok(())
}

fn require_version(record: &AgentRecord, version: u64) -> Result<(), StateError> {
    if record.version != version {
        return Err(fail("manifest version mismatch"));
    }
    Ok(())
}

struct Plan<'a> {
    state: &'a StateDB,
    accounts: BTreeMap<[u8; 32], Account>,
    storage: Vec<(Hash256, Hash256, Vec<u8>)>,
}

impl Plan<'_> {
    fn account(&mut self, address: Hash256) -> &mut Account {
        self.accounts.entry(address.0).or_insert_with(|| {
            self.state
                .get_account(&address)
                .unwrap_or_else(|| Account::new(address, 0))
        })
    }

    fn debit(&mut self, address: Hash256, amount: u64) -> Result<(), StateError> {
        let account = self.account(address);
        account.balance = account
            .balance
            .checked_sub(amount)
            .ok_or_else(|| fail("insufficient balance"))?;
        Ok(())
    }

    fn credit(&mut self, address: Hash256, amount: u64) -> Result<(), StateError> {
        if is_reserved_system_account(&address) && address != v3_fee_treasury_address() {
            return Err(fail("reserved payout account"));
        }
        let account = self.account(address);
        account.balance = account
            .balance
            .checked_add(amount)
            .ok_or_else(|| fail("payout balance overflow"))?;
        Ok(())
    }

    fn metadata<T: Serialize>(
        &mut self,
        address: Hash256,
        kind: Hash256,
        value: &T,
    ) -> Result<(), StateError> {
        let bytes =
            bincode::serialize(value).map_err(|_| fail("cannot encode registry metadata"))?;
        if bytes.len() > MAX_AGENT_RECORD_BYTES {
            return Err(fail("registry metadata exceeds size bound"));
        }
        let account = self.account(address);
        if account.balance != 0
            || account.staked_balance != 0
            || (account.code_hash != Hash256::ZERO && account.code_hash != kind)
        {
            return Err(fail("registry account collision"));
        }
        account.code_hash = kind;
        account.storage_root = hash_bytes(&bytes);
        self.storage.push((address, metadata_key(), bytes));
        Ok(())
    }
}

impl StateDB {
    fn registry_metadata<T: serde::de::DeserializeOwned>(
        &self,
        address: Hash256,
    ) -> Result<Option<T>, StateError> {
        let Some(account) = self.get_account(&address) else {
            return Ok(None);
        };
        let bytes = self
            .get_storage(&address, &metadata_key())
            .ok_or_else(|| fail("missing committed metadata"))?;
        if !storage_row_committed(Some(&account), &address, &metadata_key(), &bytes) {
            return Err(fail("invalid committed metadata"));
        }
        bincode::deserialize(&bytes)
            .map(Some)
            .map_err(|_| fail("invalid metadata type"))
    }

    pub fn agent_record(&self, id: &[u8; 32]) -> Result<Option<AgentRecord>, StateError> {
        let _guard = self.agent_registry_execution.read();
        self.registry_metadata(agent_record_address(id))
    }

    pub fn agent_registry_page(
        &self,
        after: Option<[u8; 32]>,
        limit: usize,
    ) -> Result<AgentRegistryPage, StateError> {
        if !(1..=100).contains(&limit) {
            return Err(fail("limit must be between 1 and 100"));
        }
        let _guard = self.agent_registry_execution.read();
        let mut candidates = BTreeSet::new();
        let kind = record_kind();
        for entry in &self.accounts {
            if entry.code_hash == kind && after.is_none_or(|cursor| *entry.key() > cursor) {
                candidates.insert(*entry.key());
                if candidates.len() > limit + 1 {
                    candidates.pop_last();
                }
            }
        }
        let more = candidates.len() > limit;
        let addresses: Vec<_> = candidates.into_iter().take(limit).collect();
        let next_cursor = if more {
            addresses.last().map(|id| Hash256(*id).to_hex())
        } else {
            None
        };
        let agents = addresses
            .into_iter()
            .map(|address| {
                self.registry_metadata(Hash256(address))?
                    .ok_or_else(|| fail("registry entry disappeared"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(AgentRegistryPage {
            agents,
            next_cursor,
        })
    }

    pub fn validate_agent_registry_transaction(&self, tx: &Transaction) -> Result<(), StateError> {
        let _guard = self.agent_registry_execution.read();
        self.plan_agent_registry(tx).map(|_| ())
    }

    fn plan_agent_registry(&self, tx: &Transaction) -> Result<AgentRegistryTransition, StateError> {
        let TxBody::AgentRegistry(body) = &tx.body else {
            return Err(fail("wrong transaction family"));
        };
        if body.chain_domain != agent_registry_domain() {
            return Err(fail("wrong chain domain"));
        }
        let Signature::MlDsa65 { public_key, .. } = &tx.signature else {
            return Err(fail("ML-DSA-65 signature required"));
        };
        self.verify_transaction_signature(tx)
            .map_err(|_| fail("invalid ML-DSA-65 signature"))?;
        let signer = hash_bytes(public_key).0;
        if is_reserved_system_account(&tx.from) || tx.fee < crate::V3_MIN_TRANSFER_FEE {
            return Err(fail("reserved sender or insufficient transaction fee"));
        }
        if tx.size() > crate::V3_MAX_TRANSACTION_BYTES as usize
            || (tx.gas_limit != 0
                && !(AGENT_REGISTRY_GAS..=arc_types::transaction::gas_costs::BLOCK_GAS_LIMIT)
                    .contains(&tx.gas_limit))
        {
            return Err(fail("transaction size or gas limit exceeds bounds"));
        }
        let id = body.operation.agent_id();
        let address = agent_record_address(&id);
        let mut plan = Plan {
            state: self,
            accounts: BTreeMap::new(),
            storage: Vec::new(),
        };
        let sender = plan.account(tx.from);
        if sender.nonce != tx.nonce {
            return Err(fail("invalid sender nonce"));
        }
        sender.nonce = sender
            .nonce
            .checked_add(1)
            .ok_or_else(|| fail("sender nonce overflow"))?;
        plan.debit(tx.from, tx.fee)?;
        plan.credit(v3_fee_treasury_address(), tx.fee)?;
        let mut record = if let AgentOperation::RegisterAgent {
            slug,
            manifest_hash,
            memory_root,
            fuel_deposit,
            public_markup_bps,
        } = &body.operation
        {
            if !valid_agent_slug(slug)
                || *fuel_deposit < MIN_AGENT_DEPOSIT
                || *public_markup_bps > MAX_AGENT_MARKUP_BPS
            {
                return Err(fail("invalid slug, deposit or markup"));
            }
            if self.get_account(&address).is_some() {
                return Err(fail("slug already registered or account occupied"));
            }
            plan.debit(tx.from, *fuel_deposit)?;
            AgentRecord {
                agent_id: id,
                slug: slug.clone(),
                owner_pubkey_hash: Some(signer),
                creator: tx.from.0,
                manifest_hash: *manifest_hash,
                memory_root: *memory_root,
                version: 1,
                fuel_balance_units: u128::from(*fuel_deposit),
                status: AgentStatus::Alive,
                public_calls_total: 0,
                public_markup_bps: *public_markup_bps,
            }
        } else {
            self.registry_metadata::<AgentRecord>(address)?
                .ok_or_else(|| fail("unknown agent"))?
        };
        match &body.operation {
            AgentOperation::RegisterAgent { .. } => {}
            AgentOperation::UpdateAgentManifest {
                expected_version,
                manifest_hash,
                ..
            } => {
                require_owner(&record, &signer)?;
                require_version(&record, *expected_version)?;
                record.version = record
                    .version
                    .checked_add(1)
                    .ok_or_else(|| fail("manifest version overflow"))?;
                record.manifest_hash = *manifest_hash;
            }
            AgentOperation::CheckpointMemoryRoot {
                expected_version,
                previous_root,
                memory_root,
                authorized_job_id,
                ..
            } => {
                require_version(&record, *expected_version)?;
                if record.memory_root != *previous_root {
                    return Err(fail("stale memory root"));
                }
                if let Some(job_id) = authorized_job_id {
                    let call_address = agent_call_address(job_id);
                    let mut call: AgentCallRecord = self
                        .registry_metadata(call_address)?
                        .ok_or_else(|| fail("unknown checkpoint authorization"))?;
                    if call.agent_id != id
                        || call.worker != tx.from.0
                        || call.version != record.version
                        || call.previous_root != *previous_root
                        || call.checkpoint_root != Some(*memory_root)
                        || call.checkpoint_used
                    {
                        return Err(fail("worker checkpoint is not authorized"));
                    }
                    call.checkpoint_used = true;
                    plan.metadata(call_address, call_kind(), &call)?;
                } else {
                    require_owner(&record, &signer)?;
                }
                record.memory_root = *memory_root;
            }
            AgentOperation::FundAgentFuel { amount, .. } => {
                if *amount == 0 {
                    return Err(fail("fuel funding must be positive"));
                }
                plan.debit(tx.from, *amount)?;
                record.fuel_balance_units = record
                    .fuel_balance_units
                    .checked_add(u128::from(*amount))
                    .ok_or_else(|| fail("fuel overflow"))?;
                if record.status == AgentStatus::Hibernating
                    && record.fuel_balance_units >= MIN_AGENT_WAKE_BALANCE
                {
                    record.status = AgentStatus::Alive;
                }
            }
            AgentOperation::MeterAgentCall {
                expected_version,
                job_id,
                worker,
                creator,
                output_hash,
                worker_fee_units,
                payment,
                checkpoint_root,
                worker_authorization,
                ..
            } => {
                require_version(&record, *expected_version)?;
                if record.status != AgentStatus::Alive
                    || record.creator != *creator
                    || is_reserved_system_account(&Hash256(*worker))
                    || is_reserved_system_account(&Hash256(*creator))
                {
                    return Err(fail("agent is not alive or payout identity is invalid"));
                }
                self.require_agent_job(job_id, worker, output_hash)?;
                let Some(authorization @ Signature::MlDsa65 { .. }) = worker_authorization else {
                    return Err(fail("worker ML-DSA-65 payment authorization required"));
                };
                let authorization_hash =
                    worker_authorization_hash(tx, self.transaction_domain_hash().as_ref())
                        .ok_or_else(|| fail("invalid metering body"))?;
                authorization
                    .verify(&authorization_hash, &Hash256(*worker))
                    .map_err(|_| fail("invalid worker payment authorization"))?;
                let call_address = agent_call_address(job_id);
                if self.get_account(&call_address).is_some() {
                    return Err(fail("job already metered"));
                }
                if checkpoint_root.is_some() {
                    require_owner(&record, &signer)?;
                }
                let split = split_agent_fee(*worker_fee_units, record.public_markup_bps)
                    .ok_or_else(|| fail("invalid or overflowing metered fee"))?;
                match payment {
                    AgentCallPayment::Caller => {
                        plan.debit(tx.from, split.total)?;
                        record.public_calls_total = record
                            .public_calls_total
                            .checked_add(1)
                            .ok_or_else(|| fail("public call counter overflow"))?;
                    }
                    AgentCallPayment::OwnerFuel => {
                        require_owner(&record, &signer)?;
                        record.fuel_balance_units = record
                            .fuel_balance_units
                            .checked_sub(u128::from(split.total))
                            .ok_or_else(|| fail("insufficient agent fuel"))?;
                    }
                }
                record.fuel_balance_units = record
                    .fuel_balance_units
                    .checked_add(u128::from(split.fuel))
                    .ok_or_else(|| fail("fuel overflow"))?;
                plan.credit(Hash256(*worker), split.worker)?;
                plan.credit(Hash256(*creator), split.creator)?;
                let call = AgentCallRecord {
                    agent_id: id,
                    job_id: *job_id,
                    worker: *worker,
                    version: record.version,
                    previous_root: record.memory_root,
                    checkpoint_root: *checkpoint_root,
                    checkpoint_used: false,
                };
                plan.metadata(call_address, call_kind(), &call)?;
                if record.fuel_balance_units == 0 {
                    record.status = AgentStatus::Hibernating;
                }
            }
            AgentOperation::RenounceAgentOwner {
                expected_version, ..
            } => {
                require_owner(&record, &signer)?;
                require_version(&record, *expected_version)?;
                record.owner_pubkey_hash = None;
            }
            AgentOperation::SetAgentPaused { paused, .. } => {
                require_owner(&record, &signer)?;
                record.status = if *paused {
                    AgentStatus::Paused
                } else if record.fuel_balance_units >= MIN_AGENT_WAKE_BALANCE {
                    AgentStatus::Alive
                } else {
                    AgentStatus::Hibernating
                };
            }
        }
        plan.metadata(address, record_kind(), &record)?;
        Ok(AgentRegistryTransition {
            accounts: plan
                .accounts
                .into_iter()
                .map(|(address, account)| (Hash256(address), account))
                .collect(),
            storage: plan.storage,
        })
    }

    fn require_agent_job(
        &self,
        job_id: &[u8; 32],
        worker: &[u8; 32],
        output_hash: &[u8; 32],
    ) -> Result<(), StateError> {
        use arc_types::transaction::CommunityInferenceRewardBody;
        if *job_id == [0; 32] {
            return Err(fail("zero job ID"));
        }
        let domain = CommunityInferenceRewardBody::expected_chain_domain();
        let found = [
            CommunityInferenceRewardBody::v3_marker_address(&domain, &Hash256(*job_id)),
            CommunityInferenceRewardBody::marker_address(&domain, &Hash256(*job_id)),
        ]
        .iter()
        .any(|address| {
            self.get_account(address).is_some_and(|marker| {
                marker.nonce == 1
                    && marker.balance == 0
                    && marker.staked_balance == 0
                    && marker.code_hash.0 == *worker
                    && marker.storage_root.0 == *output_hash
            })
        });
        if !found {
            return Err(fail("no matching finalized 0x25 job receipt"));
        }
        Ok(())
    }

    pub(crate) fn execute_agent_registry(&self, tx: &Transaction) -> Result<(), StateError> {
        let _guard = self.agent_registry_execution.write();
        self.require_healthy_wal()?;
        let transition = self.plan_agent_registry(tx)?;
        let op = WalOp::AgentRegistryTransition(Box::new(transition));
        self.wal.append(op.clone(), self.height());
        self.require_healthy_wal()?;
        self.apply_wal_op(&op);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
