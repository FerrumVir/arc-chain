use arc_crypto::{Hash256, hash_bytes};
use serde::{Deserialize, Serialize};

pub const MIN_AGENT_DEPOSIT: u64 = crate::economics::ARC_BASE_UNITS;
pub const MIN_AGENT_WAKE_BALANCE: u128 = MIN_AGENT_DEPOSIT as u128;
pub const DEFAULT_AGENT_MARKUP_BPS: u16 = 2_000;
pub const MAX_AGENT_MARKUP_BPS: u16 = 10_000;
pub const AGENT_REGISTRY_GAS: u64 = 60_000;
pub const MAX_AGENT_RECORD_BYTES: usize = 320;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    Alive,
    Hibernating,
    Paused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecord {
    pub agent_id: [u8; 32],
    pub slug: String,
    pub owner_pubkey_hash: Option<[u8; 32]>,
    pub creator: [u8; 32],
    pub manifest_hash: [u8; 32],
    pub memory_root: [u8; 32],
    pub version: u64,
    pub fuel_balance_units: u128,
    pub status: AgentStatus,
    pub public_calls_total: u64,
    pub public_markup_bps: u16,
}

impl AgentRecord {
    pub fn uri(&self) -> String {
        format!("arc://{}", self.slug)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentCallPayment {
    Caller,
    OwnerFuel,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentRegistryBody {
    pub chain_domain: [u8; 32],
    pub operation: AgentOperation,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AgentOperation {
    RegisterAgent {
        slug: String,
        manifest_hash: [u8; 32],
        memory_root: [u8; 32],
        fuel_deposit: u64,
        #[serde(default = "default_agent_markup_bps")]
        public_markup_bps: u16,
    },
    UpdateAgentManifest {
        agent_id: [u8; 32],
        expected_version: u64,
        manifest_hash: [u8; 32],
    },
    CheckpointMemoryRoot {
        agent_id: [u8; 32],
        expected_version: u64,
        previous_root: [u8; 32],
        memory_root: [u8; 32],
        authorized_job_id: Option<[u8; 32]>,
    },
    FundAgentFuel {
        agent_id: [u8; 32],
        amount: u64,
    },
    MeterAgentCall {
        agent_id: [u8; 32],
        expected_version: u64,
        job_id: [u8; 32],
        worker: [u8; 32],
        creator: [u8; 32],
        output_hash: [u8; 32],
        worker_fee_units: u64,
        payment: AgentCallPayment,
        checkpoint_root: Option<[u8; 32]>,
        worker_authorization: Option<arc_crypto::Signature>,
    },
    RenounceAgentOwner {
        agent_id: [u8; 32],
        expected_version: u64,
    },
    SetAgentPaused {
        agent_id: [u8; 32],
        paused: bool,
    },
}

impl AgentOperation {
    pub fn agent_id(&self) -> [u8; 32] {
        match self {
            Self::RegisterAgent { slug, .. } => agent_id(slug),
            Self::UpdateAgentManifest { agent_id, .. }
            | Self::CheckpointMemoryRoot { agent_id, .. }
            | Self::FundAgentFuel { agent_id, .. }
            | Self::MeterAgentCall { agent_id, .. }
            | Self::RenounceAgentOwner { agent_id, .. }
            | Self::SetAgentPaused { agent_id, .. } => *agent_id,
        }
    }
}

pub fn agent_registry_domain() -> [u8; 32] {
    hash_bytes(b"arc-chain:0x415243:agent-registry:v1").0
}

pub const fn default_agent_markup_bps() -> u16 {
    DEFAULT_AGENT_MARKUP_BPS
}

pub fn worker_authorization_hash(
    tx: &crate::Transaction,
    domain: Option<&Hash256>,
) -> Option<Hash256> {
    let mut unsigned = tx.clone();
    let crate::TxBody::AgentRegistry(body) = &mut unsigned.body else {
        return None;
    };
    let AgentOperation::MeterAgentCall {
        worker_authorization,
        ..
    } = &mut body.operation
    else {
        return None;
    };
    *worker_authorization = None;
    let tx_hash = match domain {
        Some(domain) => unsigned.compute_hash_in_domain(domain),
        None => unsigned.compute_hash(),
    };
    let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-worker-payment-authorization-v1");
    hasher.update(tx_hash.as_ref());
    Some(Hash256(*hasher.finalize().as_bytes()))
}

pub fn valid_agent_slug(slug: &str) -> bool {
    (3..=40).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn agent_id(slug: &str) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-slug-v1");
    hasher.update(slug.as_bytes());
    *hasher.finalize().as_bytes()
}

pub fn manifest_commitment(prompt: &[u8], base_model: &[u8], public_tools: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-manifest-v1");
    for part in [prompt, base_model, public_tools] {
        hasher.update(&(part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    *hasher.finalize().as_bytes()
}

pub fn memory_root(chunk_hashes: &[[u8; 32]]) -> [u8; 32] {
    let mut level: Vec<[u8; 32]> = chunk_hashes
        .iter()
        .map(|hash| {
            let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-memory-leaf-v1");
            hasher.update(hash);
            *hasher.finalize().as_bytes()
        })
        .collect();
    if level.is_empty() {
        return hash_bytes(b"ARC-agent-memory-empty-v1").0;
    }
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| {
                let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-memory-node-v1");
                hasher.update(&pair[0]);
                hasher.update(pair.get(1).unwrap_or(&pair[0]));
                *hasher.finalize().as_bytes()
            })
            .collect();
    }
    let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-memory-root-v1");
    hasher.update(&(chunk_hashes.len() as u64).to_le_bytes());
    hasher.update(&level[0]);
    *hasher.finalize().as_bytes()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentFeeSplit {
    pub total: u64,
    pub worker: u64,
    pub fuel: u64,
    pub creator: u64,
}

pub fn split_agent_fee(worker: u64, markup_bps: u16) -> Option<AgentFeeSplit> {
    if worker == 0 || markup_bps > MAX_AGENT_MARKUP_BPS {
        return None;
    }
    let markup = u64::try_from(u128::from(worker) * u128::from(markup_bps) / 10_000).ok()?;
    let fuel = u64::try_from(u128::from(markup) * 3 / 4).ok()?;
    Some(AgentFeeSplit {
        total: worker.checked_add(markup)?,
        worker,
        fuel,
        creator: markup - fuel,
    })
}

pub fn agent_record_address(id: &[u8; 32]) -> Hash256 {
    registry_address(b"record", id)
}

pub fn agent_call_address(job_id: &[u8; 32]) -> Hash256 {
    registry_address(b"call", job_id)
}

const REGISTRY_PREFIX: &[u8; 8] = b"ARC-AGT:";

fn registry_address(kind: &[u8], id: &[u8; 32]) -> Hash256 {
    let mut hasher = blake3::Hasher::new_derive_key("ARC-agent-account-v1");
    hasher.update(kind);
    hasher.update(id);
    let mut address = *hasher.finalize().as_bytes();
    address[..REGISTRY_PREFIX.len()].copy_from_slice(REGISTRY_PREFIX);
    Hash256(address)
}

pub fn is_agent_registry_address(address: &Hash256) -> bool {
    address.0.starts_with(REGISTRY_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_wire_family_is_appended_and_operations_round_trip() {
        let body = crate::TxBody::AgentRegistry(AgentRegistryBody {
            chain_domain: agent_registry_domain(),
            operation: AgentOperation::RegisterAgent {
                slug: "wire-agent".into(),
                manifest_hash: [1; 32],
                memory_root: [2; 32],
                fuel_deposit: MIN_AGENT_DEPOSIT,
                public_markup_bps: DEFAULT_AGENT_MARKUP_BPS,
            },
        });
        assert_eq!(crate::TxType::AgentRegistry as u8, 0x29);
        let bytes = bincode::serialize(&body).unwrap();
        assert_eq!(&bytes[..4], &40u32.to_le_bytes());
        assert_eq!(&bytes[36..40], &0u32.to_le_bytes());
        let decoded: crate::TxBody = bincode::deserialize(&bytes).unwrap();
        assert_eq!(bincode::serialize(&decoded).unwrap(), bytes);
        let legacy = bincode::serialize(&crate::TxBody::LeaveValidator).unwrap();
        assert_eq!(legacy, 10u32.to_le_bytes());
    }

    #[test]
    fn json_registration_defaults_to_twenty_percent_markup() {
        let operation: AgentOperation = serde_json::from_value(serde_json::json!({
            "RegisterAgent": { "slug": "default-agent", "manifest_hash": vec![1; 32],
                "memory_root": vec![2; 32], "fuel_deposit": MIN_AGENT_DEPOSIT }
        }))
        .unwrap();
        let AgentOperation::RegisterAgent {
            public_markup_bps, ..
        } = operation
        else {
            panic!("registration");
        };
        assert_eq!(public_markup_bps, 2000);
    }
}
