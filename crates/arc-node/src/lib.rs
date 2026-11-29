#![recursion_limit = "256"]

pub mod benchmark;
pub mod block_stm;
pub mod build_identity;
pub mod chunk_cache;
pub mod coalesce;
pub mod community_shard_executor;
pub mod community_shard_worker;
pub mod community_sharding;
pub mod community_worker;
pub mod config;
pub mod consensus;
pub mod consensus_diagnostics;
pub mod inference_validator;
pub mod legacy_archive;
pub mod native_inference;
pub mod pipeline;
pub mod planner;
pub mod producer;
pub mod recovery_dag_wal;
pub mod row_cohort;
pub mod row_residency;
pub mod rpc;
pub mod state_sync;
pub mod twin;
#[cfg(unix)]
mod unix_listener;
pub mod validator_identity;
pub mod vrf;
pub mod worker_attestation_nonce;
pub mod worker_startup;

pub type SharedValidators = std::sync::Arc<parking_lot::RwLock<Vec<(arc_crypto::Hash256, u64)>>>;
