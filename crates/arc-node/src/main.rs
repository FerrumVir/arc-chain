mod community_shard_cli;
mod config;
mod legacy_retirement;
mod recovery_descriptor;
mod validator_identity;

use anyhow::{Context, Result, bail, ensure};
use arc_crypto::{Hash256, hash_bytes};
use arc_mempool::Mempool;
use arc_net::transport::{
    InboundMessage, OutboundMessage, run_transport_with_readiness_and_shutdown,
};
use arc_node::{
    benchmark::BenchmarkPool,
    consensus::{ConsensusManager, RecoveryDagRollover},
    recovery_dag_wal::{
        BaselineDagAnchor, BaselineState as DagBaselineState, CurrentStreamSummary, DagCursor,
        GenerationInput, GenerationPin, GenerationStore, HARD_MAX_RETENTION_ROUND_SPAN,
        RecoveryDagBinding as GenerationDagBinding, RetainedDagRecord, RetainedRecordKind,
        RetentionLimits, StoreAuditStatus, TornSuffix, VerifiedGeneration,
        create_private_directory_durably, rename_for_durable_publish,
    },
    rpc,
};
use arc_state::StateDB;
use arc_types::Block;
use clap::{CommandFactory, Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;
use zeroize::{Zeroize, Zeroizing};

fn parse_desktop_lifecycle_nonce(encoded: &str) -> std::result::Result<[u8; 32], String> {
    if encoded.len() != 64
        || !encoded
            .as_bytes()
            .iter()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    {
        return Err("must contain exactly 64 lowercase hexadecimal characters".to_string());
    }
    let decoded = hex::decode(encoded)
        .map_err(|_| "must contain exactly 64 lowercase hexadecimal characters".to_string())?;
    decoded
        .try_into()
        .map_err(|_| "must decode to exactly 32 bytes".to_string())
}

#[derive(Parser)]
#[command(name = "arc-node", version, about = "ARC Chain Node")]
struct Cli {
    /// Offline ARCCHKPT creation, approval, verification, and activation.
    #[command(subcommand)]
    operator_command: Option<OperatorCommand>,

    /// RPC listen address (changed from 9090 to avoid Prometheus default port conflict)
    #[arg(long, default_value = "127.0.0.1:9944")]
    rpc: String,

    /// Permission-sealed Unix RPC listener for production reverse proxies.
    /// Conflicts with an explicitly supplied --rpc TCP address.
    #[arg(long, value_name = "PATH", conflicts_with = "rpc")]
    rpc_unix: Option<PathBuf>,

    /// P2P listen port (QUIC) (changed from 9091 to avoid Transmission BitTorrent default)
    #[arg(long, default_value_t = 9945)]
    p2p_port: u16,

    /// Validator stake in ARC. 0 (the default) = observer / community node.
    ///
    /// DEFAULT CHANGED from 5,000,000 to 0, deliberately.
    ///
    /// Voting membership and voting power come only from the approved genesis
    /// or checkpoint. A transport peer's `--stake` claim never joins or changes
    /// the live validator set. Operators must keep this value consistent with
    /// the local validator's approved genesis entry.
    #[arg(long, default_value_t = 0)]
    stake: u64,

    /// Data directory for WAL/snapshots
    #[arg(long, default_value = "./arc-data")]
    data_dir: String,

    /// Private desktop shutdown capability file inside --data-dir.
    ///
    /// Packaged Windows nodes use CREATE_NO_WINDOW and therefore cannot
    /// receive a console control event. The desktop writes an authenticated
    /// sibling request file instead; no network shutdown endpoint is exposed.
    #[arg(long)]
    desktop_shutdown_token_file: Option<PathBuf>,

    /// Session-bound desktop-to-node namespace handoff capability.
    #[arg(
        long,
        value_name = "64_HEX_CHARS",
        requires = "desktop_shutdown_token_file",
        value_parser = parse_desktop_lifecycle_nonce
    )]
    desktop_lifecycle_nonce: Option<[u8; 32]>,

    /// Bootstrap peer addresses (comma-separated host:port)
    #[arg(long, value_delimiter = ',')]
    peers: Vec<String>,

    /// Path to a seeds file (one peer address per line, # comments allowed).
    /// Seeds are merged with --peers. Useful for testnet bootstrap.
    #[arg(long)]
    seeds_file: Option<String>,

    /// TEMPORARY: restrict outgoing validator frames to original protocol-3
    /// types 0x01..0x12 during an existing v3 fleet upgrade. Disables network
    /// history/checkpoint transfer and absence/finality/native vote gossip.
    /// Remove on every validator after the fleet upgrade, before native
    /// activation. Authentication, proposal gates, and durable state stay intact.
    #[arg(
        long,
        default_value_t = false,
        conflicts_with_all = ["native_inference_activation", "native_inference_runtime", "recovery_checkpoint"]
    )]
    legacy_v3_wire: bool,

    /// HTTPS origin for a seed/community RPC service. Repeat once per seed
    /// (or provide a comma-separated ARC_COMMUNITY_RPC_URLS value). These
    /// URLs drive worker registration/claims/results and 5-of-6 reward
    /// approvals; they are never derived from P2P peer addresses.
    #[arg(
        long = "community-rpc-url",
        env = "ARC_COMMUNITY_RPC_URLS",
        value_delimiter = ',',
        action = clap::ArgAction::Append,
        value_name = "URL"
    )]
    community_rpc_urls: Vec<String>,

    /// DANGEROUS: allow plaintext HTTP community RPC to a non-loopback host
    /// on a disposable development network. Production remote URLs require
    /// HTTPS. Loopback HTTP is accepted without this flag.
    #[arg(long, default_value_t = false)]
    allow_insecure_community_rpc: bool,

    /// Origins to pull the sharded-inference registry from over HTTP(S),
    /// WITHOUT joining their P2P network or consensus (comma-separated; a
    /// bare host gets port 9090 and is permitted only for loopback/dev HTTP).
    ///
    /// This exists because coordinating inference and joining a chain are
    /// separate concerns that --peers/--seeds-file conflate. Those flags join
    /// P2P and consensus traffic; older protocol versions also trusted a
    /// peer's advertised stake, creating the phantom-validator hazard that v3
    /// now removes. A node still should not join another chain merely to use
    /// its inference pipeline. --shard-hosts is HTTP-only:
    /// GET /shards to learn the pipeline, POST /inference/forward_shard to
    /// use it. No handshake, no stake advertisement, no consensus.
    #[arg(long, value_delimiter = ',')]
    shard_hosts: Vec<String>,

    /// Minimum staked ARC required to run this node
    #[arg(long, default_value_t = 500_000)]
    min_stake: u64,

    /// Mode-0600 Ed25519 JSON keyfile created by `arc keygen`.
    /// Required for every production validator with non-zero stake.
    #[arg(long, env = "ARC_VALIDATOR_KEY_FILE")]
    validator_key_file: Option<String>,

    /// Legacy deterministic seed for an explicitly insecure disposable devnet.
    /// Requires --insecure-dev-validator-seed and numeric-loopback-only RPC,
    /// P2P, and peers; every persistent/community/reward/shard role rejects it.
    #[arg(long, env = "ARC_VALIDATOR_SEED")]
    validator_seed: Option<String>,

    /// DANGEROUS: permit seed-derived staked identities and an incomplete
    /// genesis on a disposable local development network. Never use this on
    /// a production, public, or value-bearing chain.
    #[arg(long, default_value_t = false)]
    insecure_dev_validator_seed: bool,

    /// Public label for this node in the shard registry (shown by GET /shards
    /// on every seed, so treat it as public).
    ///
    /// Defaults to a short hash of public node metadata. It must never derive
    /// from signing material because this value is broadcast to every seed.
    #[arg(long, env = "ARC_NODE_NAME")]
    node_name: Option<String>,

    /// Archive mode - disable all pruning, keep full transaction history.
    /// Use only under an operator plan that budgets unbounded history growth.
    /// The protected v0.8 production rollout enables it on all six selectable
    /// public validators so mined reward history survives host selection and
    /// restart. Requires more memory, disk space, and replay time.
    #[arg(long, default_value_t = false)]
    archive: bool,

    /// PRIVATE PROTOCOL 4: activate the native inference contract from an
    /// operator-supplied context file (JSON), on a FRESH private genesis only.
    ///
    /// Default off. This configures and activates the contract; it does NOT
    /// enable production model execution, which stays behind
    /// `CanonicalI8NativeExecutor::load_qualified` (artifact hash, versioned
    /// profile/generation commitments, explicit reference qualification).
    /// On a chain past height 0, activation additionally requires a
    /// `migration` section naming this chain, the coordinated activation
    /// height and the exact binding. Without one, a running chain is still
    /// refused. Use --print-migration-record to produce that section.
    #[arg(long, value_name = "PATH")]
    native_inference_activation: Option<PathBuf>,

    /// Print the `migration` section for --native-inference-activation and
    /// exit, without activating or touching state.
    ///
    /// The record must be IDENTICAL on every validator, so it is derived here
    /// from this node's own chain identity and the same context assembly the
    /// activation itself uses - never typed by hand. Run it on one node,
    /// review the output, and give the same section to all of them.
    ///
    /// It opens the state directory, which a running node holds locked, so
    /// run it on a stopped node or on a copy of its data directory. It
    /// activates nothing and writes no contract state.
    #[arg(
        long,
        requires = "native_inference_activation",
        requires = "migration_activation_height"
    )]
    print_migration_record: bool,

    /// The coordinated height for --print-migration-record: the single block
    /// at which every validator activates. Choose it far enough ahead that
    /// every validator is on the new binary and configured.
    #[arg(long, value_name = "HEIGHT")]
    migration_activation_height: Option<u64>,

    /// PRIVATE PROTOCOL 4: run the native inference worker loop.
    ///
    /// Default off, and requires --native-inference-activation. Activating the
    /// contract without this keeps this node's new-request admission closed.
    /// Finalization, refunds and committed-block validity remain available.
    #[arg(
        long,
        default_value_t = false,
        requires = "native_inference_activation"
    )]
    native_inference_runtime: bool,

    /// Admit NEW native paid requests locally after coordinated fleet readiness.
    /// Default closed, including after restart. Also requires a healthy native
    /// worker; does not affect committed requests, finalization or refunds.
    #[arg(long, default_value_t = false, requires = "native_inference_runtime")]
    enable_native_inference_requests: bool,

    /// Largest KV cache (bytes) one native job may use on this node. A job
    /// needing more is refused and never voted on, so it expires and refunds.
    /// The default fits the canonical 7B package on a 16 GB host.
    #[arg(long, value_name = "BYTES", default_value_t = arc_node::native_inference::DEFAULT_NATIVE_KV_BUDGET_BYTES)]
    native_kv_budget_bytes: u64,

    /// Canonical-I8 GGUF artifact for the native worker. Its bytes are hashed
    /// and must match a model hash in the activated allowlist.
    #[arg(long, value_name = "PATH")]
    native_inference_artifact: Option<PathBuf>,

    /// Explicit reference-qualification record for REAL-model execution, bound
    /// to one execution identity (see `NativeQualificationRecord`).
    ///
    /// Required for the real executor. Startup does not infer qualification:
    /// matching artifact/profile/generation hashes establish execution
    /// identity, not that the execution passed reference qualification.
    #[arg(long, value_name = "PATH")]
    native_inference_qualification: Option<PathBuf>,

    /// The approved model package manifest (`arc.model-package.v1`) for the
    /// real executor. Its hash must equal the qualification record's
    /// `package_manifest_hash`, and it must describe exactly the artifact
    /// this node loads (model package contract v1). Required with
    /// `--native-inference-qualification`.
    #[arg(long, value_name = "PATH")]
    native_package_manifest: Option<PathBuf>,

    /// This operator's own row machines (JSON; `arc_node::row_cohort`). Each
    /// runs `tensor_row_model_worker` on the same artifact and is reached over
    /// SSH with a pinned host key. Paid requests are then placed on them
    /// whenever placement predicts that is faster; the tokens are those of
    /// local execution either way. Only this operator's machines may feed its
    /// vote (docs/design/assignment-node-integration.md, trust model).
    #[arg(long, value_name = "PATH", requires = "native_package_manifest")]
    native_row_workers: Option<PathBuf>,

    /// Keep only canonical norms/RoPE and bounded verified GGUF rows locally.
    /// Every primary projection requires a measured private row worker;
    /// missing coverage, transport failure or failed verification refuses the
    /// request. There is no full-model load or local generation fallback.
    #[arg(long, default_value_t = false, requires_all = ["native_row_workers", "native_inference_runtime", "native_inference_qualification"])]
    native_low_residency: bool,

    /// INTEGRATION TESTING ONLY: run the native worker with a deterministic
    /// executor that loads no model. Compiled in only with the
    /// `native-test-executor` cargo feature, so a default build cannot enable
    /// it. Evidence produced this way is protocol coverage and qualifies no
    /// model.
    #[cfg(feature = "native-test-executor")]
    #[arg(long, default_value_t = false)]
    native_inference_test_executor: bool,

    /// How many rounds of DAG history this node keeps below its commit cursor.
    ///
    /// Operator meaning: how far behind a validator may fall and still rejoin
    /// by authenticated history transfer. Beyond it, its peers no longer hold
    /// the rounds it needs and it requires an authenticated checkpoint - a
    /// different trust boundary. This is a memory choice, not a safety one:
    /// every rejoining block is validated exactly as a live one.
    #[arg(long, value_name = "ROUNDS")]
    dag_retained_rounds: Option<u64>,

    /// Publish a state snapshot every this many canonical blocks; 0 disables.
    ///
    /// Operator meaning: the upper bound on how much of the WAL a restart has
    /// to apply. Disabling it is correct - the WAL alone recovers the node -
    /// but recovery time then grows with the chain forever.
    #[arg(long, value_name = "BLOCKS")]
    snapshot_every_blocks: Option<u64>,

    /// DEVELOPMENT START BARRIER, default off: while still at round 0, wait
    /// for every genesis validator with stake to be connected before
    /// proposing, instead of the usual quorum of connected stake.
    ///
    /// With equal stake and four or more validators, quorum is smaller than
    /// the committee, so the nodes that start first advance without the last
    /// one; the last node is then permanently behind (there is no
    /// authenticated history transfer) and the commit rule halts at the first
    /// round it was due to lead. This barrier is strictly stronger than the
    /// quorum rule and only delays the first proposal. It is not a substitute
    /// for history transfer and does nothing after round 0.
    #[arg(long, default_value_t = false)]
    require_full_committee_at_genesis: bool,

    /// Enable continuous transaction generation (testnet benchmark mode).
    /// Generates transfers between genesis accounts to keep the chain busy.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = false)]
    benchmark: bool,

    /// Transactions per batch in benchmark mode.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = 500)]
    bench_batch: usize,

    /// Milliseconds between benchmark batches.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = 200)]
    bench_interval: u64,

    /// First sender index for benchmark mode (0-49). Use to partition senders
    /// across nodes in multi-node benchmarks to avoid nonce conflicts.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = 0)]
    bench_sender_start: u8,

    /// Number of senders this node owns in benchmark mode.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = 50)]
    bench_sender_count: u8,

    /// Number of signing threads in benchmark mode.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = 4)]
    bench_sign_threads: usize,

    /// Number of rayon threads for batch verification.
    #[cfg(feature = "benchmark-tools")]
    #[arg(long, default_value_t = 6)]
    bench_rayon_threads: usize,

    /// Enable proposer mode (GPU execution pipeline, state diff broadcast).
    /// Proposer nodes execute transactions and broadcast state diffs.
    /// Non-proposer nodes verify diffs without full re-execution.
    #[arg(long, default_value_t = false)]
    proposer_mode: bool,

    /// ETH-compatible JSON-RPC port (default: disabled).
    /// Enables MetaMask, Hardhat, Foundry, and other EVM tooling.
    /// Set to 0 to disable the ETH RPC server.
    #[arg(long, default_value_t = 0)]
    eth_rpc_port: u16,

    /// Bootstrap from a peer's snapshot (e.g., "127.0.0.1:9090").
    /// Downloads the full state snapshot from a running node and imports it
    /// before starting, so this node doesn't need to replay from genesis.
    #[arg(long)]
    sync_from: Option<String>,

    /// Path to node config file (TOML).
    /// Values in the config file serve as defaults; explicit CLI args take precedence.
    #[arg(long, short = 'c')]
    config: Option<String>,

    /// Path to genesis config file (TOML).
    /// Defines prefunded accounts and initial validators for custom deployments.
    #[arg(long)]
    genesis: Option<String>,

    /// Quorum-signed ARCCHKPT package to verify and activate in a fresh data
    /// directory before P2P or consensus starts.
    #[arg(long)]
    recovery_checkpoint: Option<String>,

    /// Exact content hash approved out of band for --recovery-checkpoint.
    /// The node never trusts the validator set embedded in an unpinned file.
    #[arg(long)]
    approved_recovery_manifest_hash: Option<String>,

    /// Non-zero recovery epoch expected in the approved ARCCHKPT manifest.
    #[arg(long, default_value_t = 1)]
    recovery_epoch: u64,

    /// Non-zero validator-set generation expected in the ARCCHKPT manifest.
    #[arg(long, default_value_t = 1)]
    validator_set_id: u64,

    /// Path to a GGUF model file for on-chain inference.
    /// Loads the model into INT8 cached memory at startup.
    /// Enables the /inference/run RPC endpoint with real deterministic inference.
    #[arg(long)]
    model: Option<String>,

    /// Load only the tokenizer from the GGUF file (no weights).
    /// ~30MB instead of 4GB. Use for coordinator nodes that route
    /// inference to shard-holding nodes but don't compute locally.
    #[arg(long, default_value_t = false)]
    tokenizer_only: bool,

    /// Load the complete deterministic integer model for a stake-zero
    /// community worker without advertising a validator layer shard.
    ///
    /// A normal unsharded GGUF prefers the Candle Q4 backend and keeps only
    /// the integer tokenizer in memory; that is suitable for direct local
    /// inference but cannot produce the cross-platform integer result that
    /// community reward verification recomputes. Using `--shard-range 0:N`
    /// to force integer loading is unsafe for a home worker because it also
    /// announces an overlapping, usually NAT-unreachable validator shard.
    /// This flag is the explicit full-integer, no-shard-advertisement role.
    #[arg(long, default_value_t = false)]
    full_integer_worker: bool,

    /// Run an integrated stake-zero partial-shard community worker inside this
    /// managed node without loading Candle, tokenizer-only, or full model
    /// weights, and without registering whole-model or validator shard roles.
    /// Requires explicit immutable coordinator, transaction-domain, model
    /// commitment, and working-set RAM budget pins. Defaults to 1 compute
    /// thread unless --threads is explicitly supplied.
    #[arg(long, default_value_t = false)]
    community_shard_worker: bool,

    /// Pinned coordinator base URL for --community-shard-worker (HTTPS
    /// required unless --community-shard-allow-insecure-for-loopback is set
    /// with a literal loopback address).
    #[arg(long, value_name = "URL", requires = "community_shard_worker")]
    community_shard_coordinator_url: Option<String>,

    /// Pinned nonzero 64-hex coordinator identity (32-byte Hash256) for
    /// --community-shard-worker.
    #[arg(
        long,
        value_name = "HEX64",
        value_parser = community_shard_cli::parse_nonzero_hash256,
        requires = "community_shard_worker"
    )]
    community_shard_coordinator_id: Option<Hash256>,

    /// Pinned nonzero 64-hex transaction domain (32-byte Hash256) configured
    /// by the launcher for --community-shard-worker. Cross-checked against any
    /// active local recovery domain.
    #[arg(
        long,
        value_name = "HEX64",
        value_parser = community_shard_cli::parse_nonzero_hash256,
        requires = "community_shard_worker"
    )]
    community_shard_transaction_domain: Option<Hash256>,

    /// Pinned nonzero 64-hex full-artifact BLAKE3 model_id for
    /// --community-shard-worker. Verified before execution; startup may first
    /// inspect bounded, untrusted GGUF header metadata.
    #[arg(
        long,
        value_name = "HEX64",
        value_parser = community_shard_cli::parse_nonzero_hash256,
        requires = "community_shard_worker"
    )]
    community_shard_expected_model_id: Option<Hash256>,

    /// Explicit conservative peak working-set payload budget in bytes for
    /// --community-shard-worker.
    #[arg(long, value_name = "BYTES", requires = "community_shard_worker")]
    community_shard_max_working_set_bytes: Option<u64>,

    /// Optional maximum reserved KV cache budget in bytes for
    /// --community-shard-worker (default 256 MiB, hard cap 1 GiB).
    #[arg(long, value_name = "BYTES", requires = "community_shard_worker")]
    community_shard_max_kv_cache_bytes: Option<usize>,

    /// Optional upper bound on resident layers for --community-shard-worker
    /// (must be in 1..=ceil(n_layers/2) and strictly less than n_layers).
    #[arg(long, value_name = "LAYERS", requires = "community_shard_worker")]
    community_shard_max_resident_layers: Option<usize>,

    /// Allow plaintext HTTP only for literal loopback coordinator URLs
    /// (127.0.0.1 / [::1]) in --community-shard-worker mode.
    #[arg(long, default_value_t = false, requires = "community_shard_worker")]
    community_shard_allow_insecure_for_loopback: bool,

    /// First layer index to load (inclusive). Pipeline-parallel sharding.
    /// Together with --shard-end, makes this node a SHARD HOLDER for a slice
    /// of the model. Embeddings load only when --shard-start=0; output head
    /// loads only when --shard-end=n_layers.
    /// Example: 80-layer Llama-70B split 8 ways → node 0 uses --shard-start 0
    /// --shard-end 10, node 1 uses --shard-start 10 --shard-end 20, etc.
    ///
    /// Deprecated in favor of repeated --shard-range A:B. Still accepted for
    /// backward compatibility: when set, synthesizes a single range.
    #[arg(long)]
    shard_start: Option<usize>,

    /// Last layer index to load (exclusive). Pipeline-parallel sharding.
    /// Deprecated - use --shard-range.
    #[arg(long)]
    shard_end: Option<usize>,

    /// Layer range this node holds, formatted `START:END` (END exclusive).
    /// Repeatable - every `--shard-range` adds one disjoint slice and the
    /// node announces one ShardInfo per range, so the coordinator can treat
    /// each as an independent replica. Example for 3× replication across
    /// 6 seeds holding 32 Llama-2-7B layers in 6 ranges:
    ///   --shard-range 0:6 --shard-range 11:16 --shard-range 21:26
    #[arg(long = "shard-range", value_name = "START:END")]
    shard_ranges: Vec<String>,

    /// Enable community-mode HTTP registration. When set, the node
    /// registers itself with all seeds via outbound HTTP POST to
    /// /community/register every 60s and sends a heartbeat every 15s.
    /// This makes the node visible on the dashboard and lets it
    /// participate in compute contributions without requiring inbound
    /// connectivity (no port forwarding, no public IP needed).
    /// Recommended for home / residential installs.
    #[arg(long)]
    community_mode: bool,

    /// Allow this validator to issue the v1, job-bound community inference
    /// reward transaction after a worker result is verified.
    ///
    /// Keep this OFF while any validator still runs a pre-v0.8.0 binary:
    /// older nodes cannot decode the new transaction variant. Deploy the new
    /// binary to the entire validator set first, verify one chain tip/state
    /// root, and commit one future
    /// `[chain].community_rewards_v1_activation_height` in the canonical
    /// genesis/checkpoint. This flag only opens local issuance after that
    /// consensus height is reached.
    #[arg(long, default_value_t = false)]
    enable_community_rewards_v1: bool,

    /// Coordinator: answer the waiting `/inference/run` caller as soon as the
    /// validators' shard-quorum recomputation verifies a single-worker community
    /// result and its settlement is journaled, then collect the five-of-six
    /// reward approvals on the existing settlement retry path. Approvals,
    /// retries and the 0x25 reward are unchanged. At the journal's high-water
    /// mark, beyond the epoch budgets once unpaid journaled rewards count, or
    /// when the journal write fails, a job settles exactly as with the switch
    /// off. Off by default; see docs/twin-execution.md, section 13.
    #[arg(long, default_value_t = false)]
    community_release_on_verification: bool,

    /// Coordinator: enable additive signed HTTP shard-worker lease and
    /// step-compute endpoints under /community/shards/*. Requires a loaded
    /// canonical INT8 integer --model with an exact artifact commitment.
    /// Does not expose public unverified shard dispatch or rewards. Off by default.
    #[arg(long, default_value_t = false)]
    community_shard_coordinator: bool,

    /// Validator: the community reward profiles this validator verifies, as a
    /// comma-separated list. `legacy-split-half` is today's live profile and
    /// must stay listed. Adding `rope-interleaved-v1` (the GGUF
    /// interleaved-RoPE profile) makes a shard holder keep a second copy of
    /// the Q and K rows of its layers (about 0.5 GB for 15-17 Llama-2-7B
    /// layers) and serve and announce its ranges under that profile too, and
    /// makes this validator verify and approve jobs of that profile. Nothing
    /// issues such jobs yet. Removing it again is the rollback; no binary
    /// change is needed.
    #[arg(
        long,
        env = "COMMUNITY_VERIFY_PROFILES",
        default_value = "legacy-split-half"
    )]
    community_verify_profiles: String,

    /// Coordinator: dispatch each community inference job to two community
    /// workers with distinct node keys and compare their outputs (twin
    /// execution v0). Validators recompute only on a mismatch, a spot check,
    /// a reward or a missing twin. Off by default; see docs/twin-execution.md.
    #[arg(long, default_value_t = false)]
    community_twin_execution: bool,

    /// Share of twin-matched jobs without a reward that validators still
    /// recompute, in parts per thousand (at most six an hour).
    #[arg(long, default_value_t = arc_node::twin::DEFAULT_SPOT_CHECK_PER_MILLE)]
    community_twin_spot_check_per_mille: u16,

    /// Coordinator: generate rate-limited public demo and replay jobs for
    /// idle community workers. Off by default; see docs/twin-execution.md.
    #[arg(long, default_value_t = false)]
    community_demand_pump: bool,

    /// Run the demand pump in dry-run mode: plan and log every tick without
    /// dispatching a job. Use this before enabling the pump for real.
    #[arg(long, default_value_t = false)]
    community_demand_dry_run: bool,

    /// Seconds between demand-pump ticks on this coordinator (minimum 30).
    #[arg(long, default_value_t = arc_node::twin::DEFAULT_DEMAND_INTERVAL_SECS)]
    community_demand_interval_secs: u64,

    /// Maximum open pump groups (1..=32). Default 1 preserves serial demand.
    #[arg(long, default_value_t = 1)]
    community_demand_max_groups: usize,

    /// Idle eligible workers reserved for callers (at least 2 when max-groups > 1).
    #[arg(long, default_value_t = 0)]
    community_demand_reserve_workers: usize,

    /// Pump refill in groups/hour (1..=3600); burst is max(2, max-groups).
    #[arg(long, default_value_t = arc_node::twin::DEFAULT_DEMAND_GROUPS_PER_HOUR)]
    community_demand_groups_per_hour: u32,

    /// Worker: every ten minutes, time the configured community RPC origins
    /// and send the round trips, signed, so coordinators can pair twins in
    /// different regions. Only a coarse region label is ever published.
    /// Off by default.
    #[arg(long, default_value_t = false)]
    community_region_probe: bool,

    /// One-flag community-node setup. Equivalent to `--stake 0
    /// --community-mode` PLUS auto-discovery of a Llama-2-7B GGUF from
    /// standard paths (./llama2-7b.gguf, $HOME/.arc-models/, /opt/arc/).
    /// Lets `arc-node --community` "just work" for home/residential operators
    /// with no other flags: stake-0 + auto-registers with seeds + serves
    /// local inference if a model is found on disk. If no model is found
    /// the node still runs as a community routing/observer member and
    /// prints clear download instructions with the expected sha256.
    #[arg(long, default_value_t = false)]
    community: bool,

    /// Run as a silent observer: no community registration, no heartbeat, no
    /// work claiming. The node still reads from its peers (GET only) and can
    /// act as a sharded-inference coordinator against them.
    ///
    /// Needed because community mode is auto-enabled whenever stake == 0, and
    /// stake now defaults to 0. Without this flag a plain
    /// `arc-node --seeds-file <public seeds>` would begin POSTing
    /// /community/register and /community/heartbeat to every seed in the file
    /// — writes to someone else's network that the operator never asked for.
    /// This is the flag to use when pointing a local coordinator at a network
    /// you are only allowed to read.
    #[arg(long, default_value_t = false)]
    no_community: bool,

    /// Disable automatic discovery and download of a GGUF model from standard
    /// paths (./llama2-7b.gguf, $HOME/.arc-models/, /opt/arc/, /var/lib/arc/).
    ///
    /// Use for explicit observer launches that must stay model-free even when
    /// a model file exists on disk. Incompatible with compute, model-loading,
    /// and auto-download flags.
    #[arg(
        long,
        default_value_t = false,
        conflicts_with_all = [
            "community",
            "model",
            "full_integer_worker",
            "community_shard_worker",
            "community_shard_coordinator",
            "tokenizer_only",
            "shard_ranges",
            "shard_start",
            "shard_end",
            "auto_shard_join",
            "native_inference_runtime",
            "native_inference_artifact",
        ]
    )]
    no_model_autodiscovery: bool,

    /// Keep this computer from idle-sleeping while the community worker
    /// computes a job, so an assignment is not lost halfway (macOS
    /// `caffeinate`, Linux `systemd-inhibit`, Windows
    /// `SetThreadExecutionState`). The computer can still sleep between jobs
    /// and when its lid closes. Off by default; the desktop app passes it
    /// only when the user turns on "Keep awake while a job runs".
    #[arg(long, default_value_t = false)]
    prevent_sleep_during_jobs: bool,

    /// Ask a seed to assign this node a layer range at boot (POST /shards/join).
    ///
    /// OFF by default. Updated coordinators fill the largest uncovered gap
    /// at existing boundaries, or replicate the exact fresh production-tiling
    /// range with the fewest holders (lowest start breaks ties). Off-grid
    /// ranges are excluded; no fresh on-grid candidate means no assignment.
    /// Planning never registers
    /// this node: it must submit a separate signed /shards/announce.
    /// Older coordinators may still assign off-grid ranges. Public-network
    /// use requires separate operator approval; prefer an explicit range.
    #[arg(long, default_value_t = false)]
    auto_shard_join: bool,

    /// Number of threads for inference compute (rayon pool width).
    ///
    /// 0 (default) uses rayon's implicit global pool, which is sized from
    /// `RAYON_NUM_THREADS` when that env var is set and from
    /// `available_parallelism()` otherwise. Any non-zero value builds a
    /// dedicated pool that `forward_shard` and local `generate` run inside,
    /// and that pool can be resized at runtime via
    /// `POST /node/threads {"threads": n}` with no restart.
    #[arg(long, default_value_t = 0)]
    threads: usize,

    /// Promote INT8 weights to INT16 storage after load.
    ///
    /// Only meaningful on aarch64, where `matmul_i16_into` dispatches to a
    /// real NEON widening kernel. On x86 this is a pure loss: `enable_i16`
    /// builds every I16Weights via `I16Weights::from_i8`, which has no f32
    /// source and therefore carries no additional precision, and the x86
    /// `dot_i16_i64` is `dot_i16_i64_avx2` → `dot_i16_i64_scalar` (the AVX-512
    /// path was reverted after segfaults). Net effect per layer: double the
    /// weight bytes streamed, identical arithmetic, identical output — plus
    /// the I8 weights are retained alongside the I16 ones, so a 15-layer
    /// holder's resident set grows by several GB.
    ///
    /// Defaults to on for aarch64, off elsewhere. Pass the flag to force it.
    #[arg(long, default_value_t = false)]
    enable_i16: bool,
}

#[derive(Clone, Debug, Subcommand)]
enum OperatorCommand {
    /// Run a standalone partial-model worker with pinned identity and memory limits.
    CommunityShardWorker(community_shard_cli::CommunityShardWorkerArgs),
    /// Print the actual native assignment policy commitment without starting
    /// a node, connecting workers, reading chain state, or loading a model.
    NativeAssignmentPolicy {
        #[arg(long)]
        row_workers: Option<PathBuf>,
        #[arg(long, requires = "row_workers")]
        low_residency: bool,
    },
    /// Create or finalize offline, create-only v0.7 community retirement evidence.
    LegacyRetirement {
        #[command(subcommand)]
        command: legacy_retirement::LegacyRetirementCommand,
    },
    /// Operate the quorum-certified ARCCHKPT recovery protocol.
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    /// Query one cryptographically pinned, stopped legacy fork without
    /// starting a node, WAL, P2P, consensus, signing, or mutation endpoint.
    Archive {
        #[command(subcommand)]
        command: ArchiveCommand,
    },
}

#[derive(Clone, Debug, Subcommand)]
enum ArchiveCommand {
    /// Serve an immutable ARCCHKPT view on an explicit GET-only transport.
    Serve {
        #[arg(long)]
        archive_manifest: String,
        #[arg(long)]
        complete: String,
        #[arg(long)]
        inventory: String,
        #[arg(long)]
        binding_index: String,
        #[arg(long)]
        binding: String,
        #[arg(long)]
        checkpoint: String,
        /// Finalized, out-of-band archive manifest SHA-256 trust root.
        #[arg(long)]
        expected_archive_manifest_sha256: String,
        /// Finalized, out-of-band COMPLETE.json SHA-256 trust root.
        #[arg(long)]
        expected_complete_sha256: String,
        #[arg(long)]
        node: String,
        /// Explicit development listener; must be loopback. Production uses
        /// --listen-unix so a crashed archive cannot be impersonated locally.
        #[arg(
            long,
            conflicts_with = "listen_unix",
            required_unless_present = "listen_unix"
        )]
        listen: Option<SocketAddr>,
        /// Permission-sealed production origin socket.
        #[arg(
            long,
            value_name = "PATH",
            conflicts_with = "listen",
            required_unless_present = "listen"
        )]
        listen_unix: Option<PathBuf>,
    },
}

#[derive(Clone, Debug, Subcommand)]
enum RecoveryCommand {
    /// Print the content hash and metadata without treating the file as trusted.
    Inspect {
        #[arg(long)]
        checkpoint: String,
    },
    /// Read one historical block from an exact, stopped legacy WAL/snapshot.
    /// This never starts a node, opens a listener, or writes source state.
    InspectLegacyBlock {
        #[arg(long)]
        data_dir: String,
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        genesis: String,
        #[arg(long)]
        legacy_validator_set: String,
        #[arg(long)]
        height: u64,
        #[arg(long)]
        expected_state_wal_sha256: String,
        #[arg(long)]
        expected_snapshot_sha256: String,
        #[arg(long)]
        expected_genesis_sha256: String,
        #[arg(long)]
        expected_legacy_validator_set_sha256: String,
        /// Explicitly permit an old WAL that predates genesis.network-hash.
        #[arg(long, default_value_t = false)]
        allow_unbound_legacy_wal: bool,
    },
    /// Derive the exact durable legacy DAG cursor from a stopped, immutable
    /// segmented WAL. This never starts a node, opens a listener, or writes
    /// the source namespace.
    InspectLegacyDagRound {
        #[arg(long)]
        dag_wal_dir: String,
    },
    /// Qualify a disposable copied peer recovery candidate offline without signing.
    QualifyPeerState {
        #[arg(long)]
        candidate_manifest: String,
        #[arg(long)]
        expected_manifest_sha256: String,
    },
    /// Inspect a copied peer recovery candidate DAG generation and target signing record without opening StateDB.
    /// Reports the two candidate finality certificate heights and preserved target signing-record highwaters.
    InspectPeerCapture {
        #[arg(long)]
        candidate_dir: String,
        #[arg(long)]
        expected_recovery_manifest_hash: String,
        #[arg(long)]
        recovery_epoch: u64,
        #[arg(long)]
        validator_set_id: u64,
        #[arg(long)]
        target_signing_record: String,
        #[arg(long)]
        expected_target_signing_record_sha256: String,
    },
    /// Materialize and strictly replay-validate the exact WAL prefix committed
    /// by a live `/sync/snapshot` capture.  The source directory is read-only;
    /// OUTPUT_DATA_DIR is create-only and contains an immutable snapshot/WAL
    /// pair suitable for use after the original writer has stopped.
    CaptureLegacySource {
        #[arg(long)]
        data_dir: String,
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        genesis: String,
        #[arg(long)]
        legacy_validator_set: String,
        #[arg(long)]
        output_data_dir: String,
        #[arg(long)]
        expected_snapshot_sha256: String,
        #[arg(long)]
        expected_genesis_sha256: String,
        #[arg(long)]
        expected_legacy_validator_set_sha256: String,
        /// Content-addressed exceptional policy for a source snapshot whose
        /// tuple has no exact durable WAL boundary. Omission keeps the normal
        /// exact-snapshot capture path.
        #[arg(
            long,
            value_name = "ABSOLUTE_JSON_PATH",
            requires = "expected_durable_wal_boundary_plan_sha256"
        )]
        durable_wal_boundary_plan: Option<String>,
        /// SHA-256 trust root for --durable-wal-boundary-plan.
        #[arg(
            long,
            value_name = "64_HEX_CHARS",
            requires = "durable_wal_boundary_plan"
        )]
        expected_durable_wal_boundary_plan_sha256: Option<String>,
        /// Explicitly permit a source WAL that predates
        /// genesis.network-hash.  The fixed output is always bound.
        #[arg(long, default_value_t = false)]
        allow_unbound_legacy_wal: bool,
    },
    /// Export an unsigned, content-addressed checkpoint from a complete legacy WAL.
    Export {
        #[arg(long)]
        data_dir: String,
        /// Exact-height LZ4 snapshot captured from /sync/snapshot alongside the WAL.
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        genesis: String,
        /// JSON array of {address, public_key, stake} records for the approved set.
        #[arg(long)]
        validator_public_keys: String,
        /// Canonical archived source set as a JSON array of {address, stake}.
        /// This must be the original eight-validator/40M legacy genesis set;
        /// runtime peer registries are never used as recovery authority.
        #[arg(long)]
        legacy_validator_set: String,
        #[arg(long)]
        output: String,
        #[arg(long)]
        source_consensus_round: u64,
        #[arg(long, default_value_t = 1)]
        recovery_epoch: u64,
        #[arg(long, default_value_t = 1)]
        validator_set_id: u64,
        /// Fixed manifest timestamp; defaults to the current Unix time in milliseconds.
        #[arg(long)]
        created_at_unix_ms: Option<u64>,
        /// Explicitly permit an old WAL that predates genesis.network-hash.
        #[arg(long, default_value_t = false)]
        allow_unbound_legacy_wal: bool,
    },
    /// Validate an unsigned candidate and append one offline validator signature.
    Sign {
        #[arg(long)]
        checkpoint: String,
        #[arg(long)]
        genesis: String,
        #[arg(long)]
        approved_manifest_hash: String,
        #[arg(long)]
        validator_key_file: String,
        #[arg(long)]
        output: String,
        #[arg(long, default_value_t = 1)]
        recovery_epoch: u64,
        #[arg(long, default_value_t = 1)]
        validator_set_id: u64,
    },
    /// Verify content, exact hash pin, network policy, and signature quorum.
    Verify {
        #[arg(long)]
        checkpoint: String,
        #[arg(long)]
        genesis: String,
        #[arg(long)]
        approved_manifest_hash: String,
        #[arg(long, default_value_t = 1)]
        recovery_epoch: u64,
        #[arg(long, default_value_t = 1)]
        validator_set_id: u64,
    },
    /// Verify the compact, release-signed projection of a quorum-certified
    /// checkpoint without downloading the full protected ARCCHKPT payload.
    VerifyDescriptor {
        #[arg(long)]
        descriptor: String,
        #[arg(long)]
        genesis: String,
    },
    /// Verify and atomically activate a checkpoint in a fresh data directory.
    Import {
        #[arg(long)]
        checkpoint: String,
        #[arg(long)]
        data_dir: String,
        #[arg(long)]
        genesis: String,
        #[arg(long)]
        approved_manifest_hash: String,
        #[arg(long, default_value_t = 1)]
        recovery_epoch: u64,
        #[arg(long, default_value_t = 1)]
        validator_set_id: u64,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryValidatorFileEntry {
    address: String,
    public_key: String,
    stake: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRecoveryValidatorFileEntry {
    address: String,
    stake: u64,
}

fn parse_recovery_hash(label: &str, value: &str) -> Result<Hash256> {
    let bare = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    Hash256::from_hex(bare)
        .map_err(|_| anyhow::anyhow!("{label} must be exactly 32 bytes of hexadecimal"))
}

fn recovery_network_from_genesis(
    genesis_path: &str,
    recovery_epoch: u64,
    validator_set_id: u64,
) -> Result<(
    config::GenesisConfig,
    arc_state::recovery::RecoveryNetworkPolicy,
)> {
    ensure!(recovery_epoch > 0, "recovery_epoch must be non-zero");
    ensure!(validator_set_id > 0, "validator_set_id must be non-zero");
    let genesis = config::load_genesis(genesis_path)
        .context("recovery requires a complete production genesis configuration")?;
    let validators = genesis.validated_validator_set(false)?;
    let genesis_hash = genesis.network_hash(false)?;
    let network = arc_state::recovery::RecoveryNetworkPolicy {
        chain_id: genesis.chain.chain_id.clone(),
        genesis_hash,
        recovery_epoch,
        validator_set_id,
        validators,
        community_rewards_v1_activation_height: genesis
            .chain
            .community_rewards_v1_activation_height,
    };
    Ok((genesis, network))
}

fn load_recovery_validator_file(path: &str) -> Result<Vec<arc_state::recovery::RecoveryValidator>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("failed to read recovery validator file {path}"))?;
    let records: Vec<RecoveryValidatorFileEntry> = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse recovery validator file {path}"))?;
    ensure!(!records.is_empty(), "recovery validator file is empty");
    records
        .into_iter()
        .enumerate()
        .map(|(index, record)| {
            let address = parse_recovery_hash(
                &format!("validator #{} address", index + 1),
                &record.address,
            )?;
            ensure!(record.stake > 0, "validator {address} has zero stake");
            let public_hex = record
                .public_key
                .strip_prefix("0x")
                .or_else(|| record.public_key.strip_prefix("0X"))
                .unwrap_or(&record.public_key);
            let public_bytes = hex::decode(public_hex)
                .with_context(|| format!("validator {address} public_key is not hexadecimal"))?;
            let public_key: [u8; 32] = public_bytes.try_into().map_err(|bytes: Vec<u8>| {
                anyhow::anyhow!(
                    "validator {address} public_key must be 32 bytes (found {})",
                    bytes.len()
                )
            })?;
            ensure!(
                hash_bytes(&public_key) == address,
                "validator {address} public_key derives to a different address"
            );
            Ok(arc_state::recovery::RecoveryValidator {
                address,
                public_key,
                stake: record.stake,
            })
        })
        .collect()
}

fn load_legacy_recovery_validator_file(path: &str) -> Result<Vec<(Hash256, u64)>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("failed to read legacy recovery validator file {path}"))?;
    let records: Vec<LegacyRecoveryValidatorFileEntry> = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse legacy recovery validator file {path}"))?;
    let validators = records
        .into_iter()
        .enumerate()
        .map(|(index, record)| {
            Ok((
                parse_recovery_hash(
                    &format!("legacy validator #{} address", index + 1),
                    &record.address,
                )?,
                record.stake,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    arc_state::recovery::canonicalize_legacy_recovery_validator_set(validators)
        .map_err(anyhow::Error::from)
        .with_context(|| format!("invalid canonical legacy validator file {path}"))
}

fn recovery_trust(
    genesis: &str,
    approved_manifest_hash: &str,
    recovery_epoch: u64,
    validator_set_id: u64,
) -> Result<arc_state::recovery::RecoveryTrustRoot> {
    let (_, network) = recovery_network_from_genesis(genesis, recovery_epoch, validator_set_id)?;
    Ok(arc_state::recovery::RecoveryTrustRoot {
        network,
        approved_manifest_hash: parse_recovery_hash(
            "approved_manifest_hash",
            approved_manifest_hash,
        )?,
    })
}

fn print_recovery_summary(
    checkpoint: &arc_state::recovery::ArcCheckpoint,
    status: &str,
    source_wal: Option<&arc_state::recovery::LegacyWalBoundaryReport>,
) -> Result<()> {
    let transition = checkpoint.manifest.transition_block()?;
    let validators = checkpoint
        .manifest
        .validators
        .iter()
        .map(|validator| {
            serde_json::json!({
                "address": format!("0x{}", validator.address.to_hex()),
                "public_key": hex::encode(validator.public_key),
                "stake": validator.stake,
            })
        })
        .collect::<Vec<_>>();
    let signatures = checkpoint
        .signatures
        .iter()
        .map(|signature| {
            let mut bytes = [0u8; 64];
            bytes[..32].copy_from_slice(&signature.signature_halves[0]);
            bytes[32..].copy_from_slice(&signature.signature_halves[1]);
            serde_json::json!({
                "validator": format!("0x{}", signature.validator.to_hex()),
                "public_key": hex::encode(signature.public_key),
                "signature": hex::encode(bytes),
            })
        })
        .collect::<Vec<_>>();
    let mut summary = serde_json::json!({
        "status": status,
        "format_version": checkpoint.manifest.format_version,
        "manifest_hash": format!("0x{}", checkpoint.manifest_hash().to_hex()),
        "signing_hash": format!("0x{}", checkpoint.manifest.signing_hash().to_hex()),
        "payload_hash": format!("0x{}", checkpoint.manifest.payload_hash.to_hex()),
        "full_state_root": format!("0x{}", checkpoint.manifest.full_state_root.to_hex()),
        "chain_id": checkpoint.manifest.chain_id,
        "genesis_hash": format!("0x{}", checkpoint.manifest.genesis_hash.to_hex()),
        "source_height": checkpoint.manifest.source_height,
        "source_block_hash": format!("0x{}", checkpoint.manifest.source_block_hash.to_hex()),
        "source_state_root": format!("0x{}", checkpoint.manifest.source_state_root.to_hex()),
        "source_consensus_round": checkpoint.manifest.source_consensus_round,
        "created_at_unix_ms": checkpoint.manifest.created_at_unix_ms,
        "transition_height": transition.header.height,
        "transition_block_hash": format!("0x{}", transition.hash.to_hex()),
        "recovery_domain": format!("0x{}", checkpoint.manifest.recovery_context().domain_hash().to_hex()),
        "recovery_epoch": checkpoint.manifest.recovery_epoch,
        "validator_set_id": checkpoint.manifest.validator_set_id,
        "protocol_version": format!(
            "{}.{}.{}",
            checkpoint.manifest.protocol_version.major,
            checkpoint.manifest.protocol_version.minor,
            checkpoint.manifest.protocol_version.patch,
        ),
        "community_rewards_v1_activation_height": checkpoint.manifest.community_rewards_v1_activation_height,
        "validator_count": checkpoint.manifest.validators.len(),
        "signature_count": checkpoint.signatures.len(),
        "validators": validators,
        "signatures": signatures,
        "source_validator_count": checkpoint.payload.validators.len(),
        "source_validator_stake": checkpoint.payload.staking_pool,
        "source_validator_set_hash": format!("0x{}", checkpoint.payload.source_validator_set_hash().to_hex()),
        "community_reward_issuance_policy": arc_state::community_reward_issuance_policy(),
        "community_reward_issuance_policy_hash": format!("0x{}", arc_state::community_reward_issuance_policy_hash().to_hex()),
    });
    if let Some(source_wal) = source_wal {
        let summary = summary
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("recovery summary is not a JSON object"))?;
        summary.insert(
            "source_wal_original_bytes".into(),
            source_wal.source_wal_original_bytes.into(),
        );
        summary.insert(
            "source_wal_accepted_prefix_bytes".into(),
            source_wal.source_wal_accepted_prefix_bytes.into(),
        );
        summary.insert(
            "source_wal_quarantined_tail_bytes".into(),
            source_wal.source_wal_quarantined_tail_bytes.into(),
        );
        summary.insert(
            "source_wal_tail_reason".into(),
            source_wal.source_wal_tail_reason.clone().into(),
        );
    }
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryReadOnlyInput {
    device: u64,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
    sha256: String,
    size: u64,
    mtime_ns: i64,
    ctime_ns: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryReadOnlyDirectory {
    device: u64,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
    mtime_ns: i64,
    ctime_ns: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryCapturedHead {
    height: u64,
    block_hash: String,
    state_root: String,
}

const DURABLE_WAL_BOUNDARY_PLAN_SCHEMA_V1: &str = "arc.recovery.durable-wal-boundary-plan.v1";
const DURABLE_WAL_BOUNDARY_PLAN_SCHEMA_V2: &str = "arc.recovery.durable-wal-boundary-plan.v2";
const DURABLE_WAL_BOUNDARY_SELECTION_POLICY_V1: &str =
    "strict-latest-complete-final-frame-wal-boundary";
const DURABLE_WAL_BOUNDARY_SELECTION_POLICY_V2: &str =
    "reviewed-exact-snapshot-for-unchanged-current-head-wal";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryPinnedContent {
    sha256: String,
    size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryPinnedSnapshot {
    height: u64,
    sha256: String,
    size: u64,
    state_root: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryPinnedPathContent {
    path: String,
    sha256: String,
    size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryPinnedExactSnapshot {
    path: String,
    height: u64,
    block_hash: String,
    state_root: String,
    sha256: String,
    size: u64,
    source_receipt: RecoveryPinnedPathContent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDurableWalBoundaryPlan {
    node: String,
    schema: String,
    selection_policy: String,
    source_snapshot: RecoveryPinnedSnapshot,
    source_wal: RecoveryPinnedContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery_snapshot: Option<RecoveryPinnedExactSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoverySelectedDurableWalBoundary {
    height: u64,
    block_hash: String,
    state_root: String,
    checkpoint_sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoverySourceWalPrefix {
    device: u64,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u64,
    loader_observed_bytes: u64,
    copy_observed_bytes: u64,
    accepted_prefix_bytes: u64,
    accepted_prefix_sha256: String,
    quarantined_suffix_bytes_at_loader: u64,
    loader_tail_reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryFixedSourcePair {
    data_dir: RecoveryReadOnlyDirectory,
    state_wal: RecoveryReadOnlyInput,
    snapshot: RecoveryReadOnlyInput,
    genesis_binding: RecoveryReadOnlyInput,
    strict_replay: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryDurableWalBoundaryCapture {
    source_plan: RecoveryReadOnlyInput,
    fixed_plan: RecoveryReadOnlyInput,
    plan: LegacyDurableWalBoundaryPlan,
    selected_boundary: RecoverySelectedDurableWalBoundary,
    preserved_source_snapshot: RecoveryReadOnlyInput,
    replay_derived_snapshot: RecoveryReadOnlyInput,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct LegacySourceCaptureReceipt {
    schema: String,
    captured_at_unix_ms: u64,
    head: RecoveryCapturedHead,
    source_data_dir: RecoveryReadOnlyDirectory,
    source_wal_prefix: RecoverySourceWalPrefix,
    source_snapshot: RecoveryReadOnlyInput,
    genesis: RecoveryReadOnlyInput,
    legacy_validator_set: RecoveryReadOnlyInput,
    fixed_pair: RecoveryFixedSourcePair,
    allow_unbound_legacy_wal: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    durable_wal_boundary: Option<RecoveryDurableWalBoundaryCapture>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryLegacyDagSegment {
    name: String,
    sha256: String,
    size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct RecoveryLegacyDagNamespace {
    schema: String,
    segment_names: Vec<String>,
    inspected_tail: Vec<RecoveryLegacyDagSegment>,
}

type RecoveryMetadataProjection = (u64, u64, u32, u32, u32, u64, i64, i64);

#[cfg(unix)]
fn recovery_metadata_projection(
    metadata: &std::fs::Metadata,
) -> Result<RecoveryMetadataProjection> {
    use std::os::unix::fs::MetadataExt;
    let mtime_ns = metadata
        .mtime()
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(metadata.mtime_nsec()))
        .context("recovery input mtime exceeds i64 nanoseconds")?;
    let ctime_ns = metadata
        .ctime()
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(metadata.ctime_nsec()))
        .context("recovery input ctime exceeds i64 nanoseconds")?;
    Ok((
        metadata.dev(),
        metadata.ino(),
        metadata.mode(),
        metadata.uid(),
        metadata.gid(),
        metadata.nlink(),
        mtime_ns,
        ctime_ns,
    ))
}

#[cfg(not(unix))]
fn recovery_metadata_projection(
    metadata: &std::fs::Metadata,
) -> Result<RecoveryMetadataProjection> {
    use std::time::UNIX_EPOCH;
    let modified = metadata
        .modified()
        .context("recovery input has no modified timestamp")?
        .duration_since(UNIX_EPOCH)
        .context("recovery input modified time predates the Unix epoch")?;
    let modified_ns = i64::try_from(modified.as_nanos())
        .context("recovery input modified time exceeds i64 nanoseconds")?;
    Ok((0, 0, 0, 0, 0, 1, modified_ns, 0))
}

fn recovery_read_only_input(path: &Path, label: &str) -> Result<RecoveryReadOnlyInput> {
    use sha2::{Digest, Sha256};
    use std::io::BufReader;

    let path_metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to stat {label} {}", path.display()))?;
    ensure!(
        path_metadata.file_type().is_file() && !path_metadata.file_type().is_symlink(),
        "{label} is not a regular no-follow file: {}",
        path.display()
    );
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .with_context(|| format!("failed to no-follow open {label} {}", path.display()))?;
    let before = file
        .metadata()
        .with_context(|| format!("failed to inspect open {label} {}", path.display()))?;
    ensure!(before.is_file(), "open {label} descriptor is not regular");
    let path_projection = recovery_metadata_projection(&path_metadata)?;
    let before_projection = recovery_metadata_projection(&before)?;
    ensure!(
        before_projection == path_projection,
        "{label} pathname identity changed before its no-follow open"
    );
    ensure!(
        before_projection.5 == 1,
        "{label} must have exactly one hard link"
    );
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        let read = reader
            .read(&mut buffer)
            .with_context(|| format!("failed to hash {label}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let after = reader
        .get_ref()
        .metadata()
        .with_context(|| format!("failed to restat open {label}"))?;
    ensure!(
        before_projection == recovery_metadata_projection(&after)?,
        "{label} changed while it was hashed"
    );
    Ok(RecoveryReadOnlyInput {
        device: before_projection.0,
        inode: before_projection.1,
        mode: before_projection.2,
        uid: before_projection.3,
        gid: before_projection.4,
        nlink: before_projection.5,
        sha256: hex::encode(hasher.finalize()),
        size: before.len(),
        mtime_ns: before_projection.6,
        ctime_ns: before_projection.7,
    })
}

fn require_recovery_input_hash(
    observed: &RecoveryReadOnlyInput,
    expected: &str,
    label: &str,
) -> Result<()> {
    ensure!(
        expected.len() == 64
            && expected
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "expected {label} SHA-256 is malformed"
    );
    ensure!(
        observed.sha256 == expected,
        "{label} SHA-256 differs from the exact pin"
    );
    Ok(())
}

fn load_legacy_durable_wal_boundary_plan(
    path: &Path,
    expected_sha256: &str,
) -> Result<(
    LegacyDurableWalBoundaryPlan,
    RecoveryReadOnlyInput,
    Option<arc_state::recovery::LegacyDurableWalSnapshotExpectation>,
)> {
    ensure!(
        path.is_absolute(),
        "durable-WAL boundary plan must be absolute"
    );
    let input = recovery_read_only_input(path, "durable-WAL boundary plan")?;
    require_recovery_input_hash(&input, expected_sha256, "durable-WAL boundary plan")?;
    ensure!(
        input.size > 0 && input.size <= 64 * 1024,
        "durable-WAL boundary plan size is outside 1..=65536 bytes"
    );
    let bytes = std::fs::read(path).with_context(|| {
        format!(
            "failed to read durable-WAL boundary plan {}",
            path.display()
        )
    })?;
    ensure!(
        recovery_read_only_input(path, "durable-WAL boundary plan final recheck")? == input,
        "durable-WAL boundary plan changed while it was parsed"
    );
    let plan: LegacyDurableWalBoundaryPlan =
        serde_json::from_slice(&bytes).context("failed to parse durable-WAL boundary plan")?;
    ensure!(
        plan.node == "sgp",
        "durable-WAL boundary exception is hard-gated to the reviewed SGP source"
    );
    ensure!(
        plan.source_wal.size > 0 && plan.source_snapshot.size > 0,
        "durable-WAL boundary plan contains an empty source input"
    );
    for (label, sha256) in [
        ("source WAL", plan.source_wal.sha256.as_str()),
        ("source snapshot", plan.source_snapshot.sha256.as_str()),
    ] {
        ensure!(
            sha256.len() == 64
                && sha256
                    .bytes()
                    .all(|byte| { byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte) }),
            "durable-WAL boundary plan {label} SHA-256 is malformed"
        );
    }
    let expectation = match plan.schema.as_str() {
        DURABLE_WAL_BOUNDARY_PLAN_SCHEMA_V1 => {
            ensure!(
                plan.selection_policy == DURABLE_WAL_BOUNDARY_SELECTION_POLICY_V1
                    && plan.recovery_snapshot.is_none(),
                "durable-WAL boundary v1 plan policy differs"
            );
            Some(arc_state::recovery::LegacyDurableWalSnapshotExpectation {
                source_snapshot_height: plan.source_snapshot.height,
                source_snapshot_state_root: parse_recovery_hash(
                    "durable-WAL boundary plan source_snapshot.state_root",
                    &plan.source_snapshot.state_root,
                )?,
            })
        }
        DURABLE_WAL_BOUNDARY_PLAN_SCHEMA_V2 => {
            ensure!(
                plan.selection_policy == DURABLE_WAL_BOUNDARY_SELECTION_POLICY_V2
                    && plan.recovery_snapshot.is_some(),
                "durable-WAL boundary v2 plan policy differs"
            );
            None
        }
        _ => bail!("durable-WAL boundary plan schema is unsupported"),
    };
    Ok((plan, input, expectation))
}

fn reviewed_recovery_path(value: &str, label: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    ensure!(path.is_absolute(), "{label} must be absolute");
    ensure!(
        path.starts_with("/root/arc-recovery-live-source-captures/"),
        "{label} is outside the retained live-source capture namespace"
    );
    ensure!(
        path.components().all(|component| matches!(
            component,
            std::path::Component::RootDir | std::path::Component::Normal(_)
        )),
        "{label} contains a non-canonical path component"
    );
    Ok(path)
}

fn require_reviewed_recovery_input(
    input: &RecoveryReadOnlyInput,
    expected_sha256: &str,
    expected_size: u64,
    label: &str,
) -> Result<()> {
    require_recovery_input_hash(input, expected_sha256, label)?;
    ensure!(
        input.size == expected_size
            && input.size > 0
            && input.uid == 0
            && input.gid == 0
            && input.nlink == 1
            && input.mode & 0o022 == 0,
        "{label} size/ownership/mode differs from the reviewed pin"
    );
    Ok(())
}

fn validate_reviewed_exact_snapshot_inputs(
    plan: &LegacyDurableWalBoundaryPlan,
) -> Result<(RecoveryReadOnlyInput, RecoveryReadOnlyInput)> {
    use sha2::{Digest, Sha256};

    let reviewed = plan
        .recovery_snapshot
        .as_ref()
        .context("reviewed exact-snapshot plan lost its recovery snapshot")?;
    ensure!(
        reviewed.height > 0 && reviewed.size > 0 && reviewed.source_receipt.size > 0,
        "reviewed exact-snapshot plan contains an empty input"
    );
    let reviewed_state_root =
        parse_recovery_hash("reviewed exact-snapshot state_root", &reviewed.state_root)?;
    let reviewed_block_hash =
        parse_recovery_hash("reviewed exact-snapshot block_hash", &reviewed.block_hash)?;
    ensure!(
        reviewed_state_root != Hash256::ZERO && reviewed_block_hash != Hash256::ZERO,
        "reviewed exact-snapshot head contains a zero hash"
    );
    let snapshot_path = reviewed_recovery_path(&reviewed.path, "reviewed exact snapshot")?;
    let receipt_path = reviewed_recovery_path(
        &reviewed.source_receipt.path,
        "reviewed exact-snapshot source receipt",
    )?;
    ensure!(
        snapshot_path.file_name().and_then(|value| value.to_str()) == Some("state.snapshot.lz4")
            && snapshot_path
                .parent()
                .and_then(Path::file_name)
                .and_then(|value| value.to_str())
                == Some("fixed-source")
            && receipt_path.file_name().and_then(|value| value.to_str()) == Some("receipt.json")
            && receipt_path.parent() == snapshot_path.parent().and_then(Path::parent),
        "reviewed exact snapshot and source receipt are not one retained capture attempt"
    );
    let snapshot_input =
        recovery_read_only_input(&snapshot_path, "reviewed exact recovery snapshot")?;
    require_reviewed_recovery_input(
        &snapshot_input,
        &reviewed.sha256,
        reviewed.size,
        "reviewed exact recovery snapshot",
    )?;
    let receipt_input =
        recovery_read_only_input(&receipt_path, "reviewed exact-snapshot source receipt")?;
    require_reviewed_recovery_input(
        &receipt_input,
        &reviewed.source_receipt.sha256,
        reviewed.source_receipt.size,
        "reviewed exact-snapshot source receipt",
    )?;

    let receipt_bytes = std::fs::read(&receipt_path)
        .context("failed to read reviewed exact-snapshot source receipt")?;
    let receipt: serde_json::Value = serde_json::from_slice(&receipt_bytes)
        .context("reviewed exact-snapshot source receipt is invalid JSON")?;
    let head = receipt
        .get("head")
        .context("reviewed exact-snapshot source receipt has no head")?;
    let rust_wrapper = receipt
        .get("rust_capture")
        .context("reviewed exact-snapshot source receipt has no Rust capture")?;
    let rust = rust_wrapper
        .get("value")
        .context("reviewed exact-snapshot source receipt has no Rust value")?;
    let fixed = rust
        .get("fixed_pair")
        .context("reviewed exact-snapshot source receipt has no fixed pair")?;
    let mut rust_bytes = serde_json::to_vec(rust)?;
    rust_bytes.push(b'\n');
    let rust_sha256 = hex::encode(Sha256::digest(&rust_bytes));
    let fixed_dir = snapshot_path
        .parent()
        .context("reviewed exact snapshot has no fixed directory")?;
    ensure!(
        receipt.get("schema").and_then(serde_json::Value::as_str)
            == Some("arc.recovery.quarantine-live-source-capture.v1")
            && receipt.get("node").and_then(serde_json::Value::as_str) == Some("sgp")
            && receipt
                .get("content_sealed")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && receipt
                .get("strict_offline_replay")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && head.get("height").and_then(serde_json::Value::as_u64) == Some(reviewed.height)
            && head.get("block_hash").and_then(serde_json::Value::as_str)
                == Some(reviewed.block_hash.as_str())
            && head.get("state_root").and_then(serde_json::Value::as_str)
                == Some(reviewed.state_root.as_str())
            && receipt
                .get("fixed_pair_path")
                .and_then(serde_json::Value::as_str)
                == fixed_dir.to_str()
            && rust_wrapper
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                == Some(rust_sha256.as_str())
            && rust.get("head") == Some(head)
            && fixed
                .get("state_wal")
                .and_then(|value| value.get("sha256"))
                .and_then(serde_json::Value::as_str)
                == Some(plan.source_wal.sha256.as_str())
            && fixed
                .get("state_wal")
                .and_then(|value| value.get("size"))
                .and_then(serde_json::Value::as_u64)
                == Some(plan.source_wal.size)
            && fixed
                .get("snapshot")
                .and_then(|value| value.get("sha256"))
                .and_then(serde_json::Value::as_str)
                == Some(reviewed.sha256.as_str())
            && fixed
                .get("snapshot")
                .and_then(|value| value.get("size"))
                .and_then(serde_json::Value::as_u64)
                == Some(reviewed.size),
        "reviewed exact-snapshot receipt/content/head binding differs"
    );
    ensure!(
        recovery_read_only_input(&snapshot_path, "reviewed exact snapshot final recheck")?
            == snapshot_input
            && recovery_read_only_input(
                &receipt_path,
                "reviewed exact-snapshot source receipt final recheck",
            )? == receipt_input,
        "reviewed exact-snapshot evidence changed while it was validated"
    );
    Ok((snapshot_input, receipt_input))
}

fn recovery_directory_input(metadata: &std::fs::Metadata) -> Result<RecoveryReadOnlyDirectory> {
    let projection = recovery_metadata_projection(metadata)?;
    Ok(RecoveryReadOnlyDirectory {
        device: projection.0,
        inode: projection.1,
        mode: projection.2,
        uid: projection.3,
        gid: projection.4,
        nlink: projection.5,
        mtime_ns: projection.6,
        ctime_ns: projection.7,
    })
}

fn recovery_legacy_dag_segment_names(directory: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(directory)
        .with_context(|| format!("failed to enumerate legacy DAG WAL {}", directory.display()))?
    {
        let entry = entry
            .with_context(|| format!("failed to enumerate an entry in {}", directory.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("legacy DAG WAL contains a non-UTF-8 entry"))?;
        if !(name.starts_with("wal-") && name.ends_with(".bin")) {
            continue;
        }
        let digits = name
            .strip_prefix("wal-")
            .and_then(|value| value.strip_suffix(".bin"))
            .expect("prefix and suffix checked");
        ensure!(
            digits.len() == 8 && digits.bytes().all(|byte| byte.is_ascii_digit()),
            "legacy DAG WAL segment name is noncanonical: {name}"
        );
        names.push(name);
    }
    names.sort();
    Ok(names)
}

fn build_legacy_dag_round_inspection(dag_wal_dir: &str) -> Result<serde_json::Value> {
    use sha2::{Digest, Sha256};

    let requested = Path::new(dag_wal_dir);
    let path_metadata = std::fs::symlink_metadata(requested)
        .with_context(|| format!("failed to stat legacy DAG WAL {dag_wal_dir}"))?;
    ensure!(
        path_metadata.is_dir() && !path_metadata.file_type().is_symlink(),
        "legacy DAG WAL is not a regular no-follow directory"
    );
    let handle = arc_crypto::secret_file::open_owned_nofollow_directory(requested)
        .with_context(|| format!("failed to no-follow open legacy DAG WAL {dag_wal_dir}"))?;
    let open_metadata = handle
        .metadata()
        .context("failed to inspect open legacy DAG WAL directory")?;
    let directory_projection = recovery_metadata_projection(&open_metadata)?;
    ensure!(
        directory_projection == recovery_metadata_projection(&path_metadata)?,
        "legacy DAG WAL directory pathname changed before its no-follow open"
    );
    ensure!(
        directory_projection.2 & 0o022 == 0,
        "legacy DAG WAL directory is group/world writable"
    );

    #[cfg(any(target_os = "linux", target_os = "android"))]
    let pinned_directory = {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()))
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let pinned_directory = requested.to_path_buf();

    let names_before = recovery_legacy_dag_segment_names(&pinned_directory)?;
    ensure!(
        !names_before.is_empty(),
        "legacy DAG WAL contains no segments"
    );
    let inspection = arc_state::wal::inspect_wal_dir_tail_strict(&pinned_directory)
        .context("legacy DAG WAL tail failed strict replay")?;
    ensure!(
        inspection.source_consensus_round > 0 && inspection.inspected_entry_count > 0,
        "legacy DAG WAL has no durable positive consensus cursor"
    );
    ensure!(
        inspection.segment_count == u64::try_from(names_before.len())?,
        "legacy DAG WAL segment count changed during strict replay"
    );
    let inspected_count = usize::try_from(inspection.inspected_segment_count)
        .context("legacy DAG WAL inspected segment count exceeds usize")?;
    ensure!(
        inspected_count > 0 && inspected_count <= names_before.len(),
        "legacy DAG WAL inspected tail is malformed"
    );
    let inspected_names = &names_before[names_before.len() - inspected_count..];
    let mut identities = Vec::with_capacity(inspected_names.len());
    let mut content = Vec::with_capacity(inspected_names.len());
    for name in inspected_names {
        let identity = recovery_read_only_input(
            &pinned_directory.join(name),
            &format!("legacy DAG WAL segment {name}"),
        )?;
        ensure!(
            identity.mode & 0o022 == 0,
            "legacy DAG WAL segment {name} is group/world writable"
        );
        content.push(RecoveryLegacyDagSegment {
            name: name.clone(),
            sha256: identity.sha256.clone(),
            size: identity.size,
        });
        identities.push(identity);
    }
    let namespace = RecoveryLegacyDagNamespace {
        schema: "arc.recovery.legacy-dag-wal-namespace.v1".to_string(),
        segment_names: names_before.clone(),
        inspected_tail: content,
    };
    let namespace_value = serde_json::to_value(&namespace)?;
    let namespace_bytes = serde_json::to_vec(&namespace_value)?;
    let namespace_sha256 = hex::encode(Sha256::digest(&namespace_bytes));

    ensure!(
        names_before == recovery_legacy_dag_segment_names(&pinned_directory)?,
        "legacy DAG WAL namespace changed during inspection"
    );
    for (name, before) in inspected_names.iter().zip(&identities) {
        ensure!(
            *before
                == recovery_read_only_input(
                    &pinned_directory.join(name),
                    &format!("legacy DAG WAL segment {name} final recheck"),
                )?,
            "legacy DAG WAL segment {name} changed during inspection"
        );
    }
    ensure!(
        directory_projection == recovery_metadata_projection(&handle.metadata()?)?
            && directory_projection
                == recovery_metadata_projection(&std::fs::symlink_metadata(requested)?)?,
        "legacy DAG WAL directory changed during inspection"
    );

    let output = serde_json::json!({
        "schema": "arc.recovery.legacy-dag-round-inspection.v1",
        "status": "VERIFIED_STOPPED_DAG_CURSOR",
        "source_consensus_round": inspection.source_consensus_round,
        "first_segment": inspection.first_segment,
        "last_segment": inspection.last_segment,
        "segment_count": inspection.segment_count,
        "inspected_first_segment": inspection.inspected_first_segment,
        "inspected_segment_count": inspection.inspected_segment_count,
        "inspected_entry_count": inspection.inspected_entry_count,
        "namespace_sha256": namespace_sha256,
        "namespace": namespace_value,
        "read_only": true,
    });
    Ok(output)
}

fn inspect_legacy_dag_round(dag_wal_dir: &str) -> Result<()> {
    let output = build_legacy_dag_round_inspection(dag_wal_dir)?;
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

fn recovery_copy_input_create_new(
    source: &Path,
    output: &Path,
    label: &str,
    expected_sha256: &str,
) -> Result<RecoveryReadOnlyInput> {
    let before = recovery_read_only_input(source, label)?;
    require_recovery_input_hash(&before, expected_sha256, label)?;
    let mut source_options = OpenOptions::new();
    source_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        source_options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    }
    let mut source_file = source_options
        .open(source)
        .with_context(|| format!("failed to no-follow open {label} {}", source.display()))?;
    let mut output_options = OpenOptions::new();
    output_options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        output_options.mode(0o600);
    }
    let mut output_file = output_options
        .open(output)
        .with_context(|| format!("failed to create fixed {label} {}", output.display()))?;
    std::io::copy(&mut source_file, &mut output_file)
        .with_context(|| format!("failed to copy fixed {label}"))?;
    output_file
        .sync_all()
        .with_context(|| format!("failed to fsync fixed {label}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        output_file
            .set_permissions(std::fs::Permissions::from_mode(0o400))
            .with_context(|| format!("failed to seal fixed {label} permissions"))?;
        output_file
            .sync_all()
            .with_context(|| format!("failed to fsync fixed {label} mode"))?;
    }
    drop(output_file);
    let after = recovery_read_only_input(source, label)?;
    ensure!(before == after, "{label} changed while it was copied");
    let fixed = recovery_read_only_input(output, &format!("fixed {label}"))?;
    require_recovery_input_hash(&fixed, expected_sha256, &format!("fixed {label}"))?;
    ensure!(fixed.size == before.size, "fixed {label} size differs");
    Ok(fixed)
}

fn recovery_write_create_new(
    output: &Path,
    raw: &[u8],
    label: &str,
) -> Result<RecoveryReadOnlyInput> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(output)
        .with_context(|| format!("failed to create {label} {}", output.display()))?;
    file.write_all(raw)
        .with_context(|| format!("failed to write {label}"))?;
    file.sync_all()
        .with_context(|| format!("failed to fsync {label}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o400))
            .with_context(|| format!("failed to seal {label} permissions"))?;
        file.sync_all()
            .with_context(|| format!("failed to fsync {label} mode"))?;
    }
    drop(file);
    recovery_read_only_input(output, label)
}

fn recovery_write_replay_derived_snapshot_create_new(
    state: &StateDB,
    checkpoint_sequence: u64,
    output: &Path,
) -> Result<RecoveryReadOnlyInput> {
    let mut snapshot = state.export_snapshot();
    snapshot.wal_sequence = checkpoint_sequence;
    snapshot.accounts.sort_by_key(|entry| entry.0.0);
    for (_, entries) in &mut snapshot.storage {
        entries.sort_by_key(|entry| entry.0.0);
    }
    snapshot.storage.sort_by_key(|entry| entry.0.0);
    snapshot.contracts.sort_by_key(|entry| entry.0.0);
    ensure!(
        snapshot.block_height == state.height() && snapshot.state_root == state.get_state_root(),
        "replay-derived snapshot tuple differs from the selected durable WAL boundary"
    );
    let raw = bincode::serialize(&snapshot)
        .context("failed to serialize replay-derived legacy snapshot")?;
    ensure!(
        raw.len() <= arc_state::recovery::LEGACY_SNAPSHOT_MAX_BYTES,
        "replay-derived legacy snapshot exceeds the recovery size limit"
    );
    let compressed = lz4_flex::compress_prepend_size(&raw);
    let fixed = recovery_write_create_new(output, &compressed, "replay-derived legacy snapshot")?;
    let round_trip = arc_state::wal::Snapshot::read_from(output)
        .context("failed to re-read replay-derived legacy snapshot")?;
    ensure!(
        round_trip.block_height == snapshot.block_height
            && round_trip.state_root == snapshot.state_root
            && round_trip.wal_sequence == checkpoint_sequence,
        "sealed replay-derived snapshot tuple/sequence changed during serialization"
    );
    Ok(fixed)
}

fn recovery_copy_exact_wal_prefix(
    source_file: &mut File,
    source_projection: RecoveryMetadataProjection,
    accepted_prefix_bytes: u64,
    output: &Path,
) -> Result<(RecoveryReadOnlyInput, u64)> {
    use sha2::{Digest, Sha256};

    ensure!(
        accepted_prefix_bytes > 0,
        "accepted legacy WAL prefix is empty"
    );
    let before = source_file
        .metadata()
        .context("failed to inspect held source WAL before prefix copy")?;
    let before_projection = recovery_metadata_projection(&before)?;
    ensure!(
        (
            before_projection.0,
            before_projection.1,
            before_projection.2,
            before_projection.3,
            before_projection.4,
            before_projection.5,
        ) == (
            source_projection.0,
            source_projection.1,
            source_projection.2,
            source_projection.3,
            source_projection.4,
            source_projection.5,
        ),
        "source WAL identity changed before fixed-prefix copy"
    );
    ensure!(
        before.len() >= accepted_prefix_bytes,
        "source WAL was truncated before fixed-prefix copy"
    );
    source_file
        .seek(SeekFrom::Start(0))
        .context("failed to rewind held source WAL")?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut fixed = options
        .open(output)
        .with_context(|| format!("failed to create fixed WAL {}", output.display()))?;
    let mut remaining = accepted_prefix_bytes;
    let mut copied_hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    while remaining != 0 {
        let requested = usize::try_from(remaining.min(buffer.len() as u64))?;
        let read = source_file
            .read(&mut buffer[..requested])
            .context("failed to read held source WAL prefix")?;
        ensure!(read != 0, "source WAL ended inside the accepted prefix");
        fixed
            .write_all(&buffer[..read])
            .context("failed to write fixed WAL prefix")?;
        copied_hasher.update(&buffer[..read]);
        remaining -= read as u64;
    }
    fixed
        .sync_all()
        .context("failed to fsync fixed WAL prefix")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fixed
            .set_permissions(std::fs::Permissions::from_mode(0o400))
            .context("failed to seal fixed WAL permissions")?;
        fixed.sync_all().context("failed to fsync fixed WAL mode")?;
    }
    drop(fixed);
    let copied_sha256 = hex::encode(copied_hasher.finalize());

    source_file
        .seek(SeekFrom::Start(0))
        .context("failed to rewind source WAL for prefix recheck")?;
    let mut remaining = accepted_prefix_bytes;
    let mut recheck_hasher = Sha256::new();
    while remaining != 0 {
        let requested = usize::try_from(remaining.min(buffer.len() as u64))?;
        let read = source_file
            .read(&mut buffer[..requested])
            .context("failed to re-read held source WAL prefix")?;
        ensure!(read != 0, "source WAL was truncated during prefix recheck");
        recheck_hasher.update(&buffer[..read]);
        remaining -= read as u64;
    }
    ensure!(
        copied_sha256 == hex::encode(recheck_hasher.finalize()),
        "source WAL accepted-prefix bytes changed during capture"
    );
    let after = source_file
        .metadata()
        .context("failed to inspect held source WAL after prefix copy")?;
    let after_projection = recovery_metadata_projection(&after)?;
    ensure!(
        (
            after_projection.0,
            after_projection.1,
            after_projection.2,
            after_projection.3,
            after_projection.4,
            after_projection.5,
        ) == (
            source_projection.0,
            source_projection.1,
            source_projection.2,
            source_projection.3,
            source_projection.4,
            source_projection.5,
        ),
        "source WAL identity changed during fixed-prefix copy"
    );
    ensure!(
        after.len() >= before.len(),
        "source WAL did not remain append-only during fixed-prefix copy"
    );
    let fixed_input = recovery_read_only_input(output, "fixed legacy state WAL")?;
    ensure!(
        fixed_input.size == accepted_prefix_bytes && fixed_input.sha256 == copied_sha256,
        "fixed WAL prefix identity differs from copied source bytes"
    );
    Ok((fixed_input, after.len()))
}

fn exact_legacy_inspection_block(state: &StateDB, height: u64) -> Result<Block> {
    ensure!(
        height <= state.height(),
        "requested legacy block height is above the persisted head"
    );
    let block = state
        .get_block(height)
        .with_context(|| format!("requested legacy block height {height} is absent"))?;
    ensure!(
        block.header.height == height && block.hash == Block::compute_hash(&block.header),
        "requested legacy block identity/hash is inconsistent"
    );
    Ok(block)
}

const RECOVERY_DAG_BINDING_VERSION: u16 = 2;
const RECOVERY_DAG_BINDING_FILE: &str = "recovery-dag.binding.json";
const RECOVERY_DAG_PIN_SCHEMA: &str = "arc.recovery.dag-generation-pin.v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryDagBinding {
    format_version: u16,
    manifest_hash: Hash256,
    consensus_domain: arc_consensus::ConsensusDomain,
    validator_set_commitment: Hash256,
    source_height: u64,
    transition_height: u64,
    source_consensus_round: u64,
    initial_consensus_round: u64,
}

#[derive(Clone, Debug)]
struct RecoveryDagStartup {
    data_dir: PathBuf,
    wal_dir: PathBuf,
    binding: RecoveryDagBinding,
    archived_legacy_wal: Option<PathBuf>,
}

#[derive(Debug)]
struct RecoveryDagReplay {
    current_round: u64,
    next_commit_round: u64,
    transactions: Vec<arc_types::Transaction>,
    repaired_commit: Option<(Hash256, u64)>,
}

const LIVE_DAG_ROLLOVER_PERCENT: u64 = 90;
const LIVE_DAG_ROLLOVER_ROUND_HEADROOM: u64 = 64;

struct LiveRecoveryDagRollover {
    store: GenerationStore,
    startup: RecoveryDagStartup,
    current: parking_lot::Mutex<VerifiedGeneration>,
}

impl LiveRecoveryDagRollover {
    fn projected_usage(
        generation: &VerifiedGeneration,
        writer: &arc_node::recovery_dag_wal::ActiveLogWriter,
        upcoming: &[RetainedDagRecord],
    ) -> Result<(u64, u64, u64)> {
        let inspection = writer.inspection();
        ensure!(
            writer.generation_pin() == generation.pin
                && inspection.generation_pin == generation.pin,
            "live recovery DAG writer differs from its selected generation"
        );
        let upcoming = writer
            .project_batch_usage(upcoming)
            .map_err(|error| anyhow::anyhow!("project live recovery DAG batch: {error}"))?;
        let record_count = generation
            .manifest
            .retained_records
            .record_count
            .checked_add(inspection.record_count)
            .and_then(|count| count.checked_add(upcoming.appended_records))
            .ok_or_else(|| anyhow::anyhow!("live recovery DAG record count overflows"))?;
        let payload_bytes = generation
            .manifest
            .retained_records
            .payload_bytes
            .checked_add(inspection.payload_bytes)
            .and_then(|bytes| bytes.checked_add(upcoming.appended_payload_bytes))
            .ok_or_else(|| anyhow::anyhow!("live recovery DAG payload size overflows"))?;
        let maximum_round = upcoming
            .maximum_round
            .into_iter()
            .chain(inspection.last_round)
            .max()
            .unwrap_or(generation.manifest.dag_cursor.current_round);
        Ok((record_count, payload_bytes, maximum_round))
    }

    fn projection_fits_hard_limits(
        generation: &VerifiedGeneration,
        projection: (u64, u64, u64),
    ) -> bool {
        let limits = generation.manifest.retained_records.limits;
        projection.0 <= limits.max_records
            && projection.1 <= limits.max_payload_bytes
            && projection.2 >= generation.manifest.dag_cursor.retention_floor_round
            && projection.2 <= generation.manifest.dag_cursor.retention_ceiling_round
    }

    fn projection_needs_rollover(
        generation: &VerifiedGeneration,
        projection: (u64, u64, u64),
    ) -> bool {
        let limits = generation.manifest.retained_records.limits;
        let record_target = limits.max_records.saturating_mul(LIVE_DAG_ROLLOVER_PERCENT) / 100;
        let payload_target = limits
            .max_payload_bytes
            .saturating_mul(LIVE_DAG_ROLLOVER_PERCENT)
            / 100;
        let round_target = generation
            .manifest
            .dag_cursor
            .retention_ceiling_round
            .saturating_sub(LIVE_DAG_ROLLOVER_ROUND_HEADROOM);
        projection.0 >= record_target
            || projection.1 >= payload_target
            || projection.2 >= round_target
    }
}

impl RecoveryDagRollover for LiveRecoveryDagRollover {
    fn prepare_append(
        &self,
        state: &StateDB,
        engine: &arc_consensus::ConsensusEngine,
        writer: arc_node::recovery_dag_wal::ActiveLogWriter,
        upcoming: &[RetainedDagRecord],
    ) -> std::result::Result<arc_node::recovery_dag_wal::ActiveLogWriter, String> {
        let mut current = self.current.lock();
        let before = Self::projected_usage(&current, &writer, upcoming)
            .map_err(|error| format!("{error:#}"))?;
        let fits_before = Self::projection_fits_hard_limits(&current, before);
        let needs_rollover = Self::projection_needs_rollover(&current, before) || !fits_before;
        let canonical_advanced = state.height() > current.manifest.baseline_state.height;
        if !needs_rollover || !canonical_advanced {
            if !fits_before {
                return Err(
                    "recovery DAG capacity exhausted before a newer canonical compaction boundary"
                        .to_string(),
                );
            }
            return Ok(writer);
        }

        let selected_pin = current.pin;
        let expected_active_pin = writer.inspection().pin();
        drop(writer);
        let (records, summary) = stream_recovery_generation_records(
            &self.store,
            &current.manifest.binding,
            selected_pin,
        )
        .map_err(|error| format!("stage live recovery DAG rollover: {error:#}"))?;
        if summary.active_pin != expected_active_pin || summary.active_suffix != TornSuffix::Clean {
            return Err(
                "live recovery DAG changed or tore after its rollover pin was selected".to_string(),
            );
        }
        let successor = compact_replayed_recovery_generation(
            &self.store,
            state,
            &self.startup,
            &current,
            &summary,
            engine,
            &records,
        )
        .map_err(|error| format!("publish live recovery DAG rollover: {error:#}"))?;
        if successor.pin == selected_pin {
            return Err(
                "live recovery DAG threshold requested rollover but produced no successor"
                    .to_string(),
            );
        }
        let successor_writer = self
            .store
            .open_current_active_writer(&successor.manifest.binding, successor.pin)
            .map_err(|error| format!("open live recovery DAG successor writer: {error}"))?;
        let after = Self::projected_usage(&successor, &successor_writer, upcoming)
            .map_err(|error| format!("{error:#}"))?;
        if !Self::projection_fits_hard_limits(&successor, after) {
            return Err(
                "compacted recovery DAG still lacks capacity for the next durable batch"
                    .to_string(),
            );
        }
        *current = successor;
        Ok(successor_writer)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryDagExternalPin {
    schema: String,
    recovery_manifest_hash: Hash256,
    generation: GenerationPin,
}

fn recovery_dag_pin_path(data_dir: &Path, manifest_hash: Hash256) -> PathBuf {
    data_dir.join(format!("recovery-dag.{}.pin.json", manifest_hash.to_hex()))
}

fn read_recovery_dag_pin(
    data_dir: &Path,
    manifest_hash: Hash256,
) -> Result<Option<RecoveryDagExternalPin>> {
    let path = recovery_dag_pin_path(data_dir, manifest_hash);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect recovery DAG pin {}", path.display()));
        }
    };
    ensure!(
        metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
        "recovery DAG pin {} must be a regular file",
        path.display()
    );
    ensure!(
        metadata.len() <= 64 * 1024,
        "recovery DAG pin {} exceeds 64 KiB",
        path.display()
    );
    let pin: RecoveryDagExternalPin = serde_json::from_slice(
        &std::fs::read(&path)
            .with_context(|| format!("failed to read recovery DAG pin {}", path.display()))?,
    )
    .with_context(|| format!("invalid recovery DAG pin {}", path.display()))?;
    ensure!(
        pin.schema == RECOVERY_DAG_PIN_SCHEMA && pin.recovery_manifest_hash == manifest_hash,
        "recovery DAG pin {} has a foreign schema or checkpoint binding",
        path.display()
    );
    Ok(Some(pin))
}

fn write_recovery_dag_pin_atomically(
    data_dir: &Path,
    manifest_hash: Hash256,
    generation: GenerationPin,
) -> Result<()> {
    let path = recovery_dag_pin_path(data_dir, manifest_hash);
    if let Ok(metadata) = std::fs::symlink_metadata(&path) {
        ensure!(
            metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
            "recovery DAG pin {} must be a regular file",
            path.display()
        );
    }
    let pin = RecoveryDagExternalPin {
        schema: RECOVERY_DAG_PIN_SCHEMA.to_owned(),
        recovery_manifest_hash: manifest_hash,
        generation,
    };
    let mut bytes = serde_json::to_vec(&pin)?;
    bytes.push(b'\n');
    arc_crypto::secret_file::durably_replace_private(&path, &bytes).with_context(|| {
        format!(
            "failed to durably activate recovery DAG pin {}",
            path.display()
        )
    })
}

fn prepare_replayed_consensus_state(
    state: &StateDB,
    genesis_validators: &[(Hash256, u64)],
) -> Result<()> {
    if state.recovery_context().is_some() {
        let height = state.height();
        let anchor = state
            .get_block(height)
            .ok_or_else(|| anyhow::anyhow!("recovered state has no canonical block at {height}"))?;
        let computed = state.get_state_root();
        ensure!(
            computed == anchor.header.state_root,
            "recovered state root changed after replay: block {} commits {}, replay computes {}",
            height,
            anchor.header.state_root,
            computed
        );
        tracing::info!(
            height,
            state_root = %computed,
            "Recovered validator/state replay rechecked against its canonical block"
        );
    } else if !genesis_validators.is_empty() {
        if let Some(binding) = state.native_inference_context() {
            arc_state::inference_contract_state::genesis_committee_matches_binding(
                genesis_validators,
                &binding.members,
            )
            .map_err(|message| anyhow::anyhow!(message))?;
        }
        state.seed_genesis_validators(genesis_validators);
        tracing::info!(
            "Seeded {} genesis validators into StateDB.validators",
            genesis_validators.len()
        );
    }
    Ok(())
}

fn rebuild_replayed_derived_indexes(state: &StateDB) {
    let tier1 = state.rebuild_tier1_pending();
    if tier1 > 0 {
        tracing::info!(
            "Rebuilt {} Tier 1 pending requests from on-disk state",
            tier1
        );
    }
    let bonds = state.rebuild_pending_bond_releases();
    if bonds > 0 {
        tracing::info!(
            "Rebuilt {} pending inference-bond releases from on-disk escrow state",
            bonds
        );
    }
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .with_context(|| format!("failed to open directory {} for fsync", path.display()))?
        .sync_all()
        .with_context(|| format!("failed to fsync directory {}", path.display()))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn restore_legacy_dag_wal_and_read_round(dag_wal_path: &Path) -> Result<u64> {
    let namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(dag_wal_path)
            .with_context(|| {
                format!(
                    "failed to lock legacy DAG WAL directory namespace {}",
                    dag_wal_path.display()
                )
            })?;
    namespace_lock.restore_interrupted().with_context(|| {
        format!(
            "failed to restore interrupted legacy DAG WAL directory {}",
            dag_wal_path.display()
        )
    })?;
    arc_crypto::secret_file::create_private_directory_tree(namespace_lock.target()).with_context(
        || {
            format!(
                "failed to durably create legacy DAG WAL directory {}",
                dag_wal_path.display()
            )
        },
    )?;
    namespace_lock.rebarrier_existing().with_context(|| {
        format!(
            "failed to rebarrier legacy DAG WAL directory namespace {}",
            dag_wal_path.display()
        )
    })?;
    arc_state::wal::restore_interrupted_wal_namespace_rebarriers(namespace_lock.target())
        .with_context(|| {
            format!(
                "failed to restore interrupted legacy DAG WAL namespace in {}",
                dag_wal_path.display()
            )
        })?;
    Ok(arc_state::latest_block_height_in_wal_dir(
        namespace_lock.target(),
    ))
}

struct NodeDataDirLock {
    _file: File,
    startup_namespace: Option<arc_crypto::secret_file::PreparedPrivateDirectoryNamespaceLock>,
}

impl NodeDataDirLock {
    fn prepared_directory(
        &self,
    ) -> &arc_crypto::secret_file::PreparedPrivateDirectoryNamespaceLock {
        self.startup_namespace
            .as_ref()
            .expect("node data namespace is retained until persistent state opens")
    }

    fn finish_persistent_state_startup(&mut self) {
        self.startup_namespace.take();
    }
}

fn acquire_node_data_dir_lock(
    data_dir: &Path,
    desktop_lifecycle_nonce: Option<&[u8; 32]>,
) -> Result<NodeDataDirLock> {
    #[cfg(not(windows))]
    let _ = desktop_lifecycle_nonce;
    let parent = data_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_parent = parent.canonicalize().with_context(|| {
        format!(
            "node data-directory parent {} must already exist; create the parent before starting ARC",
            parent.display()
        )
    })?;
    ensure!(
        canonical_parent.is_dir(),
        "node data-directory parent {} is not a directory",
        parent.display()
    );
    let namespace_lock =
        match arc_crypto::secret_file::try_acquire_private_directory_namespace_lock(data_dir) {
            Ok(lock) => lock,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                bail!(
                    "node data directory {} is already locked by another ARC process",
                    data_dir.display()
                )
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to lock node data-directory namespace {}",
                        data_dir.display()
                    )
                });
            }
        };
    namespace_lock.restore_interrupted().with_context(|| {
        format!(
            "failed to restore interrupted node data-directory namespace {}",
            data_dir.display()
        )
    })?;
    let locked_data_dir = namespace_lock.target().to_path_buf();
    match std::fs::symlink_metadata(&locked_data_dir) {
        Ok(metadata) => ensure!(
            metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
            "node data directory {} must be a real directory",
            locked_data_dir.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect data directory {}", data_dir.display())
            });
        }
    }
    arc_crypto::secret_file::create_private_directory_tree(&locked_data_dir).with_context(
        || {
            format!(
                "failed to durably create or rebarrier private node data directory {}",
                locked_data_dir.display()
            )
        },
    )?;

    #[cfg(windows)]
    let desktop_namespace_is_proven = match desktop_lifecycle_nonce {
        Some(session_nonce) => {
            arc_crypto::secret_file::has_active_exact_desktop_lifecycle_namespace_proof(
                &locked_data_dir,
                session_nonce,
            )
            .with_context(|| {
                format!(
                    "failed to validate active desktop lifecycle namespace proof/handoff beneath {}",
                    locked_data_dir.display()
                )
            })?
        }
        None => false,
    };

    let path = locked_data_dir.join(".arc-node.lock");
    let file = open_and_try_lock_node_data_file(&path, &locked_data_dir)?;

    #[cfg(windows)]
    let (file, prepared_namespace) = if desktop_namespace_is_proven {
        let prepared = namespace_lock
            .into_desktop_lifecycle_proven(
                desktop_lifecycle_nonce.expect("proof branch requires a handoff nonce"),
            )
            .with_context(|| {
                format!(
                    "failed to authenticate prepared desktop data-directory namespace {}",
                    locked_data_dir.display()
                )
            })?;
        (file, prepared)
    } else {
        file.unlock().with_context(|| {
            format!(
                "failed to release node data lock {} before Windows namespace rebarrier",
                path.display()
            )
        })?;
        drop(file);
        let prepared = namespace_lock.rebarrier_into_prepared().with_context(|| {
            format!(
                "failed to durably rebarrier node data-directory name {}",
                locked_data_dir.display()
            )
        })?;
        let file = open_and_try_lock_node_data_file(&path, &locked_data_dir)?;
        (file, prepared)
    };
    #[cfg(not(windows))]
    let prepared_namespace = namespace_lock.rebarrier_into_prepared().with_context(|| {
        format!(
            "failed to durably rebarrier node data-directory name {}",
            locked_data_dir.display()
        )
    })?;

    let mut file = file;
    file.set_len(0)
        .with_context(|| format!("failed to reset node data lock {}", path.display()))?;
    file.write_all(
        format!("schema=arc.node.data-lock.v1\npid={}\n", std::process::id()).as_bytes(),
    )
    .with_context(|| format!("failed to write node data lock {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to fsync node data lock {}", path.display()))?;
    sync_directory(&locked_data_dir)?;
    Ok(NodeDataDirLock {
        _file: file,
        startup_namespace: Some(prepared_namespace),
    })
}

fn open_and_try_lock_node_data_file(path: &Path, locked_data_dir: &Path) -> Result<File> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
            "node data lock {} must be a regular file",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect node data lock {}", path.display()));
        }
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .with_context(|| format!("failed to open node data lock {}", path.display()))?;
    file.try_lock().with_context(|| {
        format!(
            "node data directory {} is already locked by another ARC process",
            locked_data_dir.display()
        )
    })?;
    #[cfg(windows)]
    if let Err(error) = arc_crypto::secret_file::open_owned_private_read_write_repairing(path) {
        tracing::warn!(
            path = %path.display(),
            %error,
            "could not apply the private Windows DACL to the node data lock"
        );
    }
    Ok(file)
}

fn write_recovery_dag_binding_atomically(path: &Path, binding: &RecoveryDagBinding) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(binding)?;
    bytes.push(b'\n');
    match arc_crypto::secret_file::durably_publish_new_private(path, &bytes)
        .with_context(|| format!("failed to publish recovery DAG binding {}", path.display()))?
    {
        true => Ok(()),
        false => {
            let stored = read_recovery_dag_binding(path)?;
            ensure!(
                stored == *binding,
                "concurrently published recovery DAG binding differs from the signed checkpoint"
            );
            arc_crypto::secret_file::durably_replace_private(path, &bytes).with_context(|| {
                format!(
                    "failed to rebarrier recovery DAG binding {}",
                    path.display()
                )
            })
        }
    }
}

fn read_recovery_dag_binding(path: &Path) -> Result<RecoveryDagBinding> {
    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to stat recovery DAG binding {}", path.display()))?;
    ensure!(
        metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
        "recovery DAG binding {} must be a regular file",
        path.display()
    );
    ensure!(
        metadata.len() <= 64 * 1024,
        "recovery DAG binding {} exceeds 64 KiB",
        path.display()
    );
    let bytes = std::fs::read(path)
        .with_context(|| format!("failed to read recovery DAG binding {}", path.display()))?;
    serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid recovery DAG binding {}", path.display()))
}

fn recovery_dag_binding_random_staging_name(name: &str) -> bool {
    let prefix = format!(".{RECOVERY_DAG_BINDING_FILE}.");
    let Some(value) = name.strip_prefix(&prefix) else {
        return false;
    };
    let value = value
        .strip_suffix(".tmp")
        .or_else(|| value.strip_suffix(".replace"));
    let Some(value) = value else {
        return false;
    };
    let Some((pid, nonce)) = value.split_once('.') else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|byte| byte.is_ascii_digit())
        && pid.parse::<u32>().is_ok()
        && nonce.len() == 64
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn cleanup_recovery_dag_binding_staging(path: &Path, wal_dir: &Path) -> Result<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to inspect recovery DAG binding staging {}",
                    path.display()
                )
            });
        }
    };
    ensure!(
        metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
        "recovery DAG binding staging artifact {} must be a regular file",
        path.display()
    );
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(path = %path.display(), %error, "deferring recovery DAG binding staging cleanup");
        }
        return Ok(());
    }
    if let Err(error) = sync_directory(wal_dir) {
        tracing::warn!(path = %path.display(), %error, "recovery DAG binding staging cleanup barrier will be retried");
    }
    Ok(())
}

fn activate_recovery_dag_binding(wal_dir: &Path, binding: &RecoveryDagBinding) -> Result<()> {
    let binding_path = wal_dir.join(RECOVERY_DAG_BINDING_FILE);
    let binding_tmp_path = wal_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
    if binding_path.exists() {
        let stored = read_recovery_dag_binding(&binding_path)?;
        ensure!(
            stored == *binding,
            "recovery DAG WAL binding differs from the signed active checkpoint"
        );
        match std::fs::symlink_metadata(&binding_tmp_path) {
            Ok(metadata) => {
                ensure!(
                    metadata.file_type().is_file() && !metadata.file_type().is_symlink(),
                    "staged recovery DAG binding must be a regular file"
                );
                if let Ok(staged) = read_recovery_dag_binding(&binding_tmp_path) {
                    ensure!(
                        staged == *binding,
                        "staged recovery DAG binding differs from the signed active checkpoint"
                    );
                }
                cleanup_recovery_dag_binding_staging(&binding_tmp_path, wal_dir)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to inspect staged recovery DAG binding {}",
                        binding_tmp_path.display()
                    )
                });
            }
        }
        let mut binding_bytes = serde_json::to_vec_pretty(binding)?;
        binding_bytes.push(b'\n');
        arc_crypto::secret_file::durably_replace_private(&binding_path, &binding_bytes)
            .with_context(|| {
                format!(
                    "failed to rebarrier recovery DAG binding {}",
                    binding_path.display()
                )
            })?;
        for entry in std::fs::read_dir(wal_dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if recovery_dag_binding_random_staging_name(&name) {
                let path = entry.path();
                cleanup_recovery_dag_binding_staging(&path, wal_dir)?;
            }
        }
        return Ok(());
    }

    let entries: Vec<_> = std::fs::read_dir(wal_dir)
        .with_context(|| format!("failed to inspect {}", wal_dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut unrelated = Vec::new();
    let mut staged_binding = false;
    for entry in entries {
        let path = entry.path();
        if path == binding_tmp_path {
            let staged = match read_recovery_dag_binding(&binding_tmp_path) {
                Ok(staged) => staged,
                Err(_) => {
                    cleanup_recovery_dag_binding_staging(&binding_tmp_path, wal_dir)?;
                    continue;
                }
            };
            ensure!(
                staged == *binding,
                "staged recovery DAG binding differs from the signed active checkpoint"
            );
            staged_binding = true;
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if recovery_dag_binding_random_staging_name(&name) {
            cleanup_recovery_dag_binding_staging(&path, wal_dir)?;
            continue;
        }
        unrelated.push(path);
    }
    if !unrelated.is_empty() {
        bail!(
            "recovery DAG WAL {} contains data without an active binding; refusing replay",
            wal_dir.display()
        );
    }
    if staged_binding {
        rename_for_durable_publish(
            &binding_tmp_path,
            &binding_path,
            false,
            "activate staged recovery DAG binding",
        )
        .context("failed to activate the fsynced recovery DAG binding")?;
        sync_directory(wal_dir)?;
        return Ok(());
    }
    write_recovery_dag_binding_atomically(&binding_path, binding)
}

fn archive_legacy_dag_wal(data_dir: &Path, manifest_hash: Hash256) -> Result<Option<PathBuf>> {
    let requested_legacy = data_dir.join("dag-wal");
    let namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(&requested_legacy)
            .with_context(|| {
                format!(
                    "failed to lock legacy DAG WAL directory namespace {}",
                    requested_legacy.display()
                )
            })?;
    namespace_lock.restore_interrupted().with_context(|| {
        format!(
            "failed to restore interrupted legacy DAG WAL directory {} before archival",
            requested_legacy.display()
        )
    })?;
    let legacy = namespace_lock.target().to_path_buf();
    let requested_archive = legacy
        .parent()
        .unwrap_or(data_dir)
        .join(format!("dag-wal.pre-recovery-{}", manifest_hash.to_hex()));
    let archive_namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(&requested_archive)
            .with_context(|| {
                format!(
                    "failed to lock legacy DAG archive directory namespace {}",
                    requested_archive.display()
                )
            })?;
    archive_namespace_lock
        .restore_interrupted()
        .with_context(|| {
            format!(
                "failed to restore interrupted legacy DAG archive directory {}",
                requested_archive.display()
            )
        })?;
    let archive = archive_namespace_lock.target().to_path_buf();
    let legacy_metadata = match std::fs::symlink_metadata(&legacy) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect legacy DAG WAL {}", legacy.display()));
        }
    };
    let archive_metadata = match std::fs::symlink_metadata(&archive) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect legacy DAG archive {}", archive.display())
            });
        }
    };
    if let Some(metadata) = archive_metadata.as_ref() {
        ensure!(
            metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
            "legacy DAG archive {} must be a real directory",
            archive.display()
        );
    }
    match (legacy_metadata.as_ref(), archive_metadata.as_ref()) {
        (None, None) => return Ok(None),
        (None, Some(_)) => {
            arc_crypto::secret_file::create_private_directory_tree(&archive).with_context(
                || {
                    format!(
                        "failed to secure visible legacy DAG archive {}",
                        archive.display()
                    )
                },
            )?;
            archive_namespace_lock
                .rebarrier_existing()
                .with_context(|| {
                    format!(
                        "failed to rebarrier visible legacy DAG archive {}",
                        archive.display()
                    )
                })?;
            return Ok(Some(archive));
        }
        (Some(_), Some(_)) => {
            bail!(
                "both legacy DAG WAL {} and archive {} exist; refusing ambiguous recovery startup",
                legacy.display(),
                archive.display()
            );
        }
        (Some(_), None) => {}
    }
    let metadata = legacy_metadata.expect("legacy metadata checked above");
    ensure!(
        metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
        "legacy DAG WAL {} must be a real directory before archival",
        legacy.display()
    );
    rename_for_durable_publish(&legacy, &archive, false, "archive legacy recovery DAG WAL")
        .with_context(|| {
            format!(
                "failed to archive legacy DAG WAL {} as {}",
                legacy.display(),
                archive.display()
            )
        })?;
    arc_crypto::secret_file::create_private_directory_tree(&archive).with_context(|| {
        format!(
            "failed to secure published legacy DAG archive {}",
            archive.display()
        )
    })?;
    archive_namespace_lock
        .rebarrier_existing()
        .with_context(|| {
            format!(
                "failed to rebarrier published legacy DAG archive {}",
                archive.display()
            )
        })?;
    sync_directory(data_dir)?;
    Ok(Some(archive))
}

fn checkpoint_validator_set_commitment(
    manifest: &arc_state::recovery::RecoveryManifest,
) -> Result<Hash256> {
    ensure!(
        !manifest.validators.is_empty(),
        "recovery checkpoint validator set is empty"
    );
    let encoded = bincode::serialize(&(manifest.validator_set_id, manifest.validators.as_slice()))
        .context("failed to encode the fixed recovery validator set")?;
    let mut hasher = blake3::Hasher::new_derive_key("ARC-recovery-DAG-validator-set-commitment-v1");
    hasher.update(&(encoded.len() as u64).to_be_bytes());
    hasher.update(&encoded);
    Ok(Hash256(*hasher.finalize().as_bytes()))
}

fn prepare_recovery_dag_startup(
    data_dir: &Path,
    state: &StateDB,
) -> Result<Option<RecoveryDagStartup>> {
    let Some(context) = state.recovery_context() else {
        return Ok(None);
    };
    let manifest_hash = state
        .recovery_manifest_hash()
        .ok_or_else(|| anyhow::anyhow!("recovery state is missing its manifest hash"))?;
    let checkpoint_path = data_dir.join(format!("recovery-{}.arcchkpt", manifest_hash.to_hex()));
    let checkpoint =
        arc_state::recovery::ArcCheckpoint::read_from(&checkpoint_path).with_context(|| {
            format!(
                "failed to reopen active recovery checkpoint {} for DAG binding",
                checkpoint_path.display()
            )
        })?;
    ensure!(
        checkpoint.manifest_hash() == manifest_hash,
        "active recovery checkpoint hash changed before DAG startup"
    );
    ensure!(
        checkpoint.manifest.recovery_context() == context,
        "active recovery checkpoint context differs from replayed state"
    );
    checkpoint
        .verify_content()
        .context("active recovery checkpoint content failed DAG startup validation")?;
    let transition_height = checkpoint
        .manifest
        .source_height
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("recovery transition height overflows u64"))?;
    ensure!(
        state.height() >= transition_height,
        "replayed recovery state height {} precedes transition height {}",
        state.height(),
        transition_height
    );
    let initial_consensus_round = checkpoint
        .manifest
        .source_consensus_round
        .checked_add(1)
        .ok_or_else(|| anyhow::anyhow!("recovery source consensus round overflows u64"))?;
    let binding = RecoveryDagBinding {
        format_version: RECOVERY_DAG_BINDING_VERSION,
        manifest_hash,
        consensus_domain: arc_consensus::ConsensusDomain::new(
            context.domain_hash(),
            context.recovery_epoch,
            context.validator_set_id,
        ),
        validator_set_commitment: checkpoint_validator_set_commitment(&checkpoint.manifest)?,
        source_height: checkpoint.manifest.source_height,
        transition_height,
        source_consensus_round: checkpoint.manifest.source_consensus_round,
        initial_consensus_round,
    };

    let archived_legacy_wal = archive_legacy_dag_wal(data_dir, manifest_hash)?;
    let wal_dir = data_dir.join(format!("dag-wal-recovery-{}", manifest_hash.to_hex()));
    match std::fs::symlink_metadata(&wal_dir) {
        Ok(metadata) => ensure!(
            metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
            "recovery DAG WAL {} must be a real directory",
            wal_dir.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect recovery DAG WAL {}", wal_dir.display())
            });
        }
    }
    create_private_directory_durably(&wal_dir).with_context(|| {
        format!(
            "failed to create/rebarrier recovery DAG WAL {}",
            wal_dir.display()
        )
    })?;

    activate_recovery_dag_binding(&wal_dir, &binding)?;

    Ok(Some(RecoveryDagStartup {
        data_dir: data_dir.to_path_buf(),
        wal_dir,
        binding,
        archived_legacy_wal,
    }))
}

fn generation_dag_binding(startup: &RecoveryDagStartup) -> Result<GenerationDagBinding> {
    ensure!(
        startup.binding.manifest_hash != Hash256::ZERO,
        "recovery generation is missing its ARCCHKPT hash"
    );
    ensure!(
        startup.binding.validator_set_commitment != Hash256::ZERO,
        "recovery generation has an empty validator-set commitment"
    );
    Ok(GenerationDagBinding {
        recovery_manifest_hash: startup.binding.manifest_hash,
        recovery_domain: startup.binding.consensus_domain.domain_hash,
        validator_set_commitment: startup.binding.validator_set_commitment,
    })
}

fn canonical_dag_baseline(state: &StateDB) -> Result<DagBaselineState> {
    let height = state.height();
    let block = state
        .get_block(height)
        .ok_or_else(|| anyhow::anyhow!("canonical DAG baseline block {height} is missing"))?;
    let state_root = state.get_state_root();
    ensure!(
        block.header.state_root == state_root,
        "canonical DAG baseline block {} commits {}, live state computes {}",
        block.hash,
        block.header.state_root,
        state_root
    );
    Ok(DagBaselineState {
        height,
        block_hash: block.hash,
        state_root,
        dag_anchor: None,
    })
}

fn validate_recovery_generation_anchor(
    state: &StateDB,
    startup: &RecoveryDagStartup,
    generation: &VerifiedGeneration,
) -> Result<()> {
    let baseline = &generation.manifest.baseline_state;
    ensure!(
        baseline.height >= startup.binding.transition_height && baseline.height <= state.height(),
        "recovery DAG generation baseline height {} is outside canonical state {}..={} ",
        baseline.height,
        startup.binding.transition_height,
        state.height()
    );
    let block = state.get_block(baseline.height).ok_or_else(|| {
        anyhow::anyhow!(
            "recovery DAG generation baseline block {} is missing",
            baseline.height
        )
    })?;
    ensure!(
        block.hash == baseline.block_hash && block.header.state_root == baseline.state_root,
        "recovery DAG generation baseline differs from canonical block {}",
        baseline.height
    );
    let committed_block_count = baseline
        .height
        .checked_sub(startup.binding.transition_height)
        .ok_or_else(|| anyhow::anyhow!("recovery DAG committed-block count underflows"))?;
    ensure!(
        generation.manifest.dag_cursor.committed_block_count == committed_block_count,
        "recovery DAG generation committed count does not match its canonical baseline"
    );
    let contiguous_next_round = startup
        .binding
        .initial_consensus_round
        .checked_add(committed_block_count)
        .ok_or_else(|| anyhow::anyhow!("recovery DAG next-commit round overflows"))?;
    let expected_next_round = if let Some(anchor) = &baseline.dag_anchor {
        ensure!(
            committed_block_count > 0
                && anchor.round >= contiguous_next_round.saturating_sub(1)
                && arc_consensus::DagBlock::decision_commitment(
                    &startup.binding.consensus_domain,
                    &anchor.hash,
                    anchor.round
                ) == block.header.proof_hash,
            "recovery DAG baseline anchor does not match the canonical decision commitment"
        );
        anchor
            .round
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("recovery DAG anchor round overflows"))?
    } else {
        contiguous_next_round
    };
    ensure!(
        generation.manifest.dag_cursor.next_dag_round == expected_next_round,
        "recovery DAG generation next-commit round differs from its canonical anchor"
    );
    Ok(())
}

fn recovery_retention_ceiling(floor_round: u64) -> Result<u64> {
    floor_round
        .checked_add(HARD_MAX_RETENTION_ROUND_SPAN)
        .ok_or_else(|| anyhow::anyhow!("recovery DAG retention ceiling overflows u64"))
}

fn initialize_recovery_generation_store(
    state: &StateDB,
    startup: &RecoveryDagStartup,
) -> Result<(GenerationStore, VerifiedGeneration)> {
    let binding = generation_dag_binding(startup)?;
    let store = GenerationStore::new(&startup.wal_dir);
    if startup.wal_dir.join("CURRENT").exists() {
        store
            .recover_interrupted_ancestor_gc(&binding)
            .context("failed to finish interrupted recovery DAG ancestor GC")?;
    }
    let external = read_recovery_dag_pin(&startup.data_dir, startup.binding.manifest_hash)?;

    let mut current = if let Some(external) = external.as_ref() {
        match store.load_current(&binding, Some(external.generation)) {
            Ok(generation) => generation,
            Err(arc_node::recovery_dag_wal::GenerationError::PinMismatch { .. }) => {
                let audit = store
                    .audit(&binding)
                    .context("failed to audit recovery DAG after an external pin mismatch")?;
                match &audit.status {
                    StoreAuditStatus::Clean
                        if audit.current.pin.sequence
                            == external.generation.sequence.saturating_add(1)
                            && audit.current.manifest.previous_generation
                                == Some(external.generation.hash) =>
                    {
                        validate_recovery_generation_anchor(state, startup, &audit.current)?;
                        write_recovery_dag_pin_atomically(
                            &startup.data_dir,
                            startup.binding.manifest_hash,
                            audit.current.pin,
                        )?;
                        audit.current
                    }
                    StoreAuditStatus::PointerBehind { heads }
                        if heads.as_slice() == [external.generation] =>
                    {
                        let successor = store
                            .verify_generation(external.generation.hash, &binding)
                            .context("externally pinned recovery DAG successor is invalid")?;
                        validate_recovery_generation_anchor(state, startup, &successor)?;
                        store
                            .activate_existing_successor(
                                audit.current.pin,
                                external.generation.hash,
                            )
                            .context("failed to activate externally pinned DAG successor")?
                    }
                    _ => bail!(
                        "recovery DAG CURRENT/external pin mismatch is not one exact crash successor"
                    ),
                }
            }
            Err(error) => return Err(error).context("failed to load pinned recovery DAG"),
        }
    } else {
        let generation = if startup.wal_dir.join("CURRENT").exists() {
            let generation = store
                .load_current(&binding, None)
                .context("failed to inspect unpinned initial recovery DAG generation")?;
            validate_recovery_generation_anchor(state, startup, &generation)?;
            ensure!(
                generation.pin.sequence == 0
                    && generation.manifest.previous_generation.is_none()
                    && generation.manifest.baseline_state.height
                        == startup.binding.transition_height
                    && generation.manifest.retained_records.record_count == 0,
                "recovery DAG CURRENT exists without a pin and is not the exact empty initial generation"
            );
            let mut observed_records = 0u64;
            let summary = store
                .stream_current_generation_and_active(&binding, generation.pin, |_| {
                    observed_records += 1;
                    Ok(())
                })
                .context("failed to verify unpinned initial recovery DAG active log")?;
            ensure!(
                observed_records == 0
                    && summary.active_record_count == 0
                    && summary.active_suffix == TornSuffix::Clean,
                "unpinned initial recovery DAG generation contains active history"
            );
            store
                .rebarrier_current_pointer(&binding, generation.pin)
                .context("failed to rebarrier unpinned initial recovery DAG CURRENT")?
        } else {
            let baseline = canonical_dag_baseline(state)?;
            ensure!(
                baseline.height == startup.binding.transition_height,
                "cannot initialize a new recovery DAG generation after canonical state advanced"
            );
            let initial_round = startup.binding.initial_consensus_round;
            let initial_input = GenerationInput {
                binding: binding.clone(),
                baseline_state: baseline,
                dag_cursor: DagCursor {
                    committed_block_count: 0,
                    next_dag_round: initial_round,
                    current_round: initial_round,
                    retention_floor_round: initial_round,
                    retention_ceiling_round: recovery_retention_ceiling(initial_round)?,
                },
                retention_limits: RetentionLimits::default(),
            };
            match store
                .resume_unselected_initial(&initial_input)
                .context("failed to resume crash-interrupted initial recovery DAG generation")?
            {
                Some(generation) => generation,
                None => store
                    .create_initial(initial_input, std::iter::empty())
                    .context("failed to create initial recovery DAG generation")?,
            }
        };
        write_recovery_dag_pin_atomically(
            &startup.data_dir,
            startup.binding.manifest_hash,
            generation.pin,
        )?;
        generation
    };

    validate_recovery_generation_anchor(state, startup, &current)?;
    let audit = store
        .audit(&binding)
        .context("failed to audit immutable recovery DAG generations")?;
    match audit.status {
        StoreAuditStatus::Clean => ensure!(
            audit.current.pin == current.pin,
            "recovery DAG audit CURRENT changed during startup"
        ),
        StoreAuditStatus::PointerBehind { ref heads }
            if heads.len() == 1 && heads[0].sequence == current.pin.sequence.saturating_add(1) =>
        {
            let successor = store
                .verify_generation(heads[0].hash, &binding)
                .context("orphan recovery DAG successor is invalid")?;
            ensure!(
                successor.manifest.previous_generation == Some(current.pin.hash),
                "orphan recovery DAG generation is not the direct crash successor"
            );
            validate_recovery_generation_anchor(state, startup, &successor)?;
            current = store
                .activate_existing_successor(current.pin, successor.pin.hash)
                .context("failed to finish crash-interrupted DAG generation activation")?;
            write_recovery_dag_pin_atomically(
                &startup.data_dir,
                startup.binding.manifest_hash,
                current.pin,
            )?;
        }
        _ => bail!("recovery DAG generation audit found a fork or ambiguous rollback"),
    }
    current = store
        .rebarrier_current_pointer(&binding, current.pin)
        .context("failed to rebarrier selected recovery DAG CURRENT")?;
    write_recovery_dag_pin_atomically(
        &startup.data_dir,
        startup.binding.manifest_hash,
        current.pin,
    )
    .context("failed to rebarrier selected recovery DAG external pin")?;
    Ok((store, current))
}

fn stream_recovery_generation_records(
    store: &GenerationStore,
    binding: &GenerationDagBinding,
    generation: GenerationPin,
) -> Result<(Vec<RetainedDagRecord>, CurrentStreamSummary)> {
    let mut records = Vec::new();
    let summary = store
        .stream_current_generation_and_active(binding, generation, |record| {
            records.push(record);
            Ok(())
        })
        .context("failed to stage the bounded recovery DAG generation")?;
    Ok((records, summary))
}

fn stage_recovery_generation_records(
    store: &GenerationStore,
    generation: &VerifiedGeneration,
) -> Result<(Vec<RetainedDagRecord>, CurrentStreamSummary)> {
    let (records, summary) =
        stream_recovery_generation_records(store, &generation.manifest.binding, generation.pin)?;
    if summary.active_suffix == TornSuffix::Clean {
        return Ok((records, summary));
    }

    let evidence = store
        .quarantine_current_active_suffix(
            &generation.manifest.binding,
            generation.pin,
            summary.active_valid_prefix_bytes,
        )
        .context("failed to quarantine the classified torn recovery DAG suffix")?;
    tracing::warn!(
        generation = %generation.pin.hash,
        valid_prefix_bytes = evidence.valid_prefix_bytes,
        quarantined_suffix_bytes = evidence.quarantined_suffix_bytes,
        quarantined_suffix_hash = %evidence.quarantined_suffix_hash,
        quarantine = %evidence.quarantine_path.display(),
        classification = ?evidence.classification,
        "Preserved and removed a torn final recovery DAG active batch"
    );

    let (clean_records, clean_summary) =
        stream_recovery_generation_records(store, &generation.manifest.binding, generation.pin)?;
    ensure!(
        clean_summary.active_suffix == TornSuffix::Clean
            && clean_records == records
            && clean_summary.active_valid_prefix_bytes == summary.active_valid_prefix_bytes,
        "recovery DAG valid prefix changed while its torn suffix was quarantined"
    );
    Ok((clean_records, clean_summary))
}

fn verify_canonical_state_block_for_dag_commit(
    state: &StateDB,
    baseline_height: u64,
    commit_index: u64,
    consensus_domain: &arc_consensus::ConsensusDomain,
    dag_block: &arc_consensus::DagBlock,
    transactions: &std::collections::HashMap<[u8; 32], arc_types::Transaction>,
) -> Result<()> {
    let height = baseline_height
        .checked_add(commit_index)
        .and_then(|height| height.checked_add(1))
        .ok_or_else(|| anyhow::anyhow!("canonical DAG/state binding height overflows u64"))?;
    let block = state.get_block(height).ok_or_else(|| {
        anyhow::anyhow!(
            "DAG commit {} has no canonical state block at height {}",
            dag_block.hash,
            height
        )
    })?;
    ensure!(
        block.header.producer == dag_block.author
            && block.header.timestamp == dag_block.timestamp
            && block.header.height == height
            && block.header.proof_hash == dag_block.state_decision_commitment(consensus_domain),
        "canonical state block {} does not bind DAG leader {} domain/hash/round/author/timestamp/height",
        block.hash,
        dag_block.hash
    );
    let mut expected_state_transactions = Vec::new();
    for hash in &dag_block.transactions {
        ensure!(
            transactions.contains_key(&hash.0),
            "DAG commit {} is missing durable transaction body {}",
            dag_block.hash,
            hash
        );
        if state
            .get_receipt(&hash.0)
            .is_some_and(|receipt| receipt.block_hash == block.hash)
        {
            expected_state_transactions.push(*hash);
        }
    }
    ensure!(
        block.tx_hashes == expected_state_transactions,
        "canonical state block {} transaction list does not match DAG commit {}",
        block.hash,
        dag_block.hash
    );
    Ok(())
}

fn replay_recovery_dag_generation(
    engine: &arc_consensus::ConsensusEngine,
    state: &StateDB,
    startup: &RecoveryDagStartup,
    generation: &VerifiedGeneration,
    records: &[RetainedDagRecord],
) -> Result<RecoveryDagReplay> {
    let installed = engine
        .install_recovery_cursor(startup.binding.source_consensus_round)
        .map_err(|error| anyhow::anyhow!("failed to install signed recovery cursor: {error}"))?;
    ensure!(
        installed == startup.binding.initial_consensus_round,
        "installed recovery cursor differs from signed DAG binding"
    );
    let cursor = &generation.manifest.dag_cursor;
    engine
        .install_recovery_generation_cursor(
            cursor.retention_floor_round,
            cursor.current_round,
            cursor.next_dag_round,
        )
        .map_err(|error| {
            anyhow::anyhow!("failed to install the pinned recovery DAG generation: {error}")
        })?;

    let expected_commits = state
        .height()
        .checked_sub(generation.manifest.baseline_state.height)
        .ok_or_else(|| anyhow::anyhow!("recovery DAG generation baseline exceeds state height"))?;
    let mut commits = 0u64;
    let mut committed_hashes = Vec::new();
    let mut transactions = std::collections::HashMap::<[u8; 32], arc_types::Transaction>::new();
    let mut transaction_payloads = std::collections::HashMap::<[u8; 32], Vec<u8>>::new();
    for record in records {
        if record.kind == RetainedRecordKind::AbsenceCertificate {
            let certificate: arc_consensus::view_change::SkipCertificate =
                bincode::deserialize(&record.payload)
                    .context("invalid retained absence certificate encoding")?;
            ensure!(
                certificate.round == record.round
                    && hash_bytes(&record.payload) == record.object_hash,
                "retained absence certificate key/round differs from its envelope"
            );
            engine.register_skip_certificate(certificate).context(
                "retained absence certificate failed domain/committee/quorum validation",
            )?;
        }
    }
    for record in records {
        match record.kind {
            RetainedRecordKind::AbsenceCertificate => {}
            RetainedRecordKind::TransactionBody => {
                let expected_hash = record.object_hash;
                let transaction: arc_types::Transaction = bincode::deserialize(&record.payload)
                    .with_context(|| format!("invalid retained DAG transaction {expected_hash}"))?;
                ensure!(
                    transaction.hash == expected_hash
                        && record.round >= cursor.retention_floor_round,
                    "retained DAG transaction key/round differs from its generation envelope"
                );
                transaction
                    .verify_signature_in_domain(&startup.binding.consensus_domain.domain_hash)
                    .map_err(|error| {
                        anyhow::anyhow!(
                            "persisted DAG transaction {} failed recovery-domain validation: {}",
                            expected_hash,
                            error
                        )
                    })?;
                if let Some(existing) = transaction_payloads.get(&expected_hash.0) {
                    ensure!(
                        existing == &record.payload,
                        "retained DAG transaction {} has conflicting bodies across rounds",
                        expected_hash
                    );
                } else {
                    transaction_payloads.insert(expected_hash.0, record.payload.clone());
                    transactions.insert(expected_hash.0, transaction);
                }
            }
            RetainedRecordKind::DagBlock => {
                let expected_hash = record.object_hash;
                let block: arc_consensus::DagBlock = bincode::deserialize(&record.payload)
                    .with_context(|| format!("invalid persisted DAG block {expected_hash}"))?;
                ensure!(
                    block.hash == expected_hash && block.round == record.round,
                    "retained DAG block key/round differs from its generation envelope"
                );
                ensure!(
                    block
                        .transactions
                        .iter()
                        .all(|hash| transactions.contains_key(&hash.0)),
                    "persisted DAG block {} is missing one or more durable transaction bodies",
                    expected_hash
                );
                engine.receive_block(&block).map_err(|error| {
                    anyhow::anyhow!(
                        "persisted DAG block {} failed recovery-domain validation: {}",
                        expected_hash,
                        error
                    )
                })?;
                let _ = engine.advance_round();
            }
            RetainedRecordKind::RoundCursor => {
                ensure!(
                    record.round >= startup.binding.initial_consensus_round
                        && record.round <= engine.current_round(),
                    "retained DAG cursor {} is not justified by replayed quorum blocks (current {})",
                    record.round,
                    engine.current_round()
                );
            }
            RetainedRecordKind::Commit => {
                let hash = record.object_hash;
                ensure!(
                    engine
                        .get_block(&hash)
                        .is_some_and(|block| block.round == record.round),
                    "retained DAG commit round differs from its authenticated block"
                );
                engine
                    .restore_recovery_commit_from_local_wal(hash)
                    .map_err(|error| {
                        anyhow::anyhow!("persisted DAG commit {hash} is invalid: {error}")
                    })?;
                commits = commits
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("recovery DAG commit count overflows u64"))?;
                committed_hashes.push(hash);
            }
        }
    }
    for (index, hash) in committed_hashes.iter().enumerate() {
        let block = engine.get_block(hash).ok_or_else(|| {
            anyhow::anyhow!("restored DAG commit {hash} disappeared during strict replay")
        })?;
        verify_canonical_state_block_for_dag_commit(
            state,
            generation.manifest.baseline_state.height,
            index as u64,
            &startup.binding.consensus_domain,
            &block,
            &transactions,
        )?;
    }

    let repaired_commit = if commits.checked_add(1) == Some(expected_commits) {
        let candidate = engine
            .restore_next_recovery_commit_from_local_wal()
            .map_err(|error| anyhow::anyhow!("cannot repair next DAG decision: {error}"))?;
        verify_canonical_state_block_for_dag_commit(
            state,
            generation.manifest.baseline_state.height,
            commits,
            &startup.binding.consensus_domain,
            &candidate,
            &transactions,
        )?;
        commits += 1;
        Some((candidate.hash, candidate.round))
    } else {
        None
    };
    ensure!(
        commits == expected_commits,
        "recovery DAG/state commit mismatch: generation delta has {}, canonical state has {} post-baseline blocks",
        commits,
        expected_commits
    );
    engine
        .finish_recovery_generation_replay()
        .map_err(|error| anyhow::anyhow!("failed to seal recovery DAG replay: {error}"))?;
    let mut transactions: Vec<_> = transactions.into_values().collect();
    transactions.sort_by_key(|transaction| transaction.hash.0);
    Ok(RecoveryDagReplay {
        current_round: engine.current_round(),
        next_commit_round: engine.last_committed_round(),
        transactions,
        repaired_commit,
    })
}

fn compact_replayed_recovery_generation(
    store: &GenerationStore,
    state: &StateDB,
    startup: &RecoveryDagStartup,
    current: &VerifiedGeneration,
    stream: &CurrentStreamSummary,
    engine: &arc_consensus::ConsensusEngine,
    records: &[RetainedDagRecord],
) -> Result<VerifiedGeneration> {
    ensure!(
        stream.generation_pin == current.pin && stream.active_pin.generation_pin == current.pin,
        "recovery DAG stream pin differs from the generation selected for compaction"
    );
    ensure!(
        stream.active_suffix == TornSuffix::Clean,
        "recovery DAG compaction requires a clean active prefix"
    );

    let mut baseline = canonical_dag_baseline(state)?;
    let committed_block_count = baseline
        .height
        .checked_sub(startup.binding.transition_height)
        .ok_or_else(|| anyhow::anyhow!("recovery DAG committed-block count underflows"))?;
    let next_dag_round = if baseline.height == current.manifest.baseline_state.height {
        validate_recovery_generation_anchor(state, startup, current)?;
        baseline.dag_anchor = current.manifest.baseline_state.dag_anchor.clone();
        current.manifest.dag_cursor.next_dag_round
    } else if committed_block_count == 0 {
        startup.binding.initial_consensus_round
    } else {
        let block = state
            .get_block(baseline.height)
            .ok_or_else(|| anyhow::anyhow!("canonical baseline disappeared"))?;
        let (hash, round) = engine
            .find_committed_anchor(&block.header.proof_hash, &startup.binding.consensus_domain)
            .ok_or_else(|| {
                anyhow::anyhow!("canonical baseline has no retained DAG decision anchor")
            })?;
        baseline.dag_anchor = Some(BaselineDagAnchor { hash, round });
        round
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("recovery DAG next-commit round overflows"))?
    };
    ensure!(
        engine.last_committed_round() >= next_dag_round,
        "replayed DAG commit cursor {} precedes canonical baseline cursor {}",
        engine.last_committed_round(),
        next_dag_round
    );
    let current_round = engine.current_round();
    ensure!(
        current_round >= next_dag_round,
        "replayed DAG current round precedes its commit cursor"
    );
    let retention_ceiling_round = recovery_retention_ceiling(next_dag_round)?;
    ensure!(
        current_round <= retention_ceiling_round,
        "replayed DAG window exceeds its hard round-span bound"
    );

    let retained: Vec<_> = records
        .iter()
        .filter(|record| {
            record.kind != RetainedRecordKind::Commit && record.round >= next_dag_round
        })
        .cloned()
        .collect();
    ensure!(
        retained
            .iter()
            .all(|record| record.round <= retention_ceiling_round),
        "retained recovery DAG record escapes the successor round window"
    );
    let cursor = DagCursor {
        committed_block_count,
        next_dag_round,
        current_round,
        retention_floor_round: next_dag_round,
        retention_ceiling_round,
    };
    let needs_compaction = stream.active_batch_count != 0
        || current.manifest.baseline_state != baseline
        || current.manifest.dag_cursor != cursor
        || current.manifest.retained_records.record_count != retained.len() as u64;
    if !needs_compaction {
        return Ok(current.clone());
    }

    let successor = store
        .append_compacted(
            current.pin,
            stream.active_pin,
            GenerationInput {
                binding: current.manifest.binding.clone(),
                baseline_state: baseline,
                dag_cursor: cursor,
                retention_limits: current.manifest.retained_records.limits,
            },
            retained,
        )
        .context("failed to publish compacted recovery DAG generation")?;
    validate_recovery_generation_anchor(state, startup, &successor)?;
    write_recovery_dag_pin_atomically(
        &startup.data_dir,
        startup.binding.manifest_hash,
        successor.pin,
    )?;
    let gc = store
        .prune_ancestors_keep_current_and_predecessor(&successor.manifest.binding, successor.pin)
        .context("failed to bound recovery DAG generation ancestry")?;
    tracing::info!(
        previous_generation = %current.pin.hash,
        generation = %successor.pin.hash,
        sequence = successor.pin.sequence,
        baseline_height = successor.manifest.baseline_state.height,
        retained_records = successor.manifest.retained_records.record_count,
        pruned_generations = gc.pruned_generations.len(),
        "Published and independently pinned a compacted recovery DAG generation"
    );
    Ok(successor)
}

include!("recovery_peer_qualification.rs");

fn run_recovery_operator_command(command: RecoveryCommand) -> Result<()> {
    match command {
        RecoveryCommand::QualifyPeerState {
            candidate_manifest,
            expected_manifest_sha256,
        } => run_qualify_peer_state_command(&candidate_manifest, &expected_manifest_sha256),
        RecoveryCommand::InspectPeerCapture {
            candidate_dir,
            expected_recovery_manifest_hash,
            recovery_epoch,
            validator_set_id,
            target_signing_record,
            expected_target_signing_record_sha256,
        } => run_inspect_peer_capture_command(InspectPeerCaptureArgs {
            candidate_dir: PathBuf::from(candidate_dir),
            expected_recovery_manifest_hash,
            recovery_epoch,
            validator_set_id,
            target_signing_record_path: PathBuf::from(target_signing_record),
            expected_target_signing_record_sha256,
        }),
        RecoveryCommand::Inspect { checkpoint } => {
            let checkpoint = arc_state::recovery::ArcCheckpoint::read_from(checkpoint)?;
            print_recovery_summary(&checkpoint, "UNTRUSTED_INSPECTION", None)
        }
        RecoveryCommand::InspectLegacyBlock {
            data_dir,
            snapshot,
            genesis,
            legacy_validator_set,
            height,
            expected_state_wal_sha256,
            expected_snapshot_sha256,
            expected_genesis_sha256,
            expected_legacy_validator_set_sha256,
            allow_unbound_legacy_wal,
        } => {
            let data_dir_path = Path::new(&data_dir);
            let data_dir_metadata = std::fs::symlink_metadata(data_dir_path)
                .with_context(|| format!("failed to stat legacy data directory {data_dir}"))?;
            ensure!(
                data_dir_metadata.is_dir() && !data_dir_metadata.file_type().is_symlink(),
                "legacy data directory is not a regular no-follow directory"
            );
            let data_dir_handle =
                arc_crypto::secret_file::open_owned_nofollow_directory(data_dir_path)
                    .with_context(|| {
                        format!("failed to no-follow open data directory {data_dir}")
                    })?;
            let data_dir_open_metadata = data_dir_handle
                .metadata()
                .context("failed to inspect open legacy data directory")?;
            let data_dir_projection = recovery_metadata_projection(&data_dir_open_metadata)?;
            ensure!(
                data_dir_projection == recovery_metadata_projection(&data_dir_metadata)?,
                "legacy data directory pathname changed before its no-follow open"
            );
            ensure!(
                data_dir_projection.3 == 0
                    && data_dir_projection.4 == 0
                    && data_dir_projection.2 & 0o022 == 0,
                "legacy data directory ownership/mode is unsafe"
            );
            let data_dir_input = RecoveryReadOnlyDirectory {
                device: data_dir_projection.0,
                inode: data_dir_projection.1,
                mode: data_dir_projection.2,
                uid: data_dir_projection.3,
                gid: data_dir_projection.4,
                nlink: data_dir_projection.5,
                mtime_ns: data_dir_projection.6,
                ctime_ns: data_dir_projection.7,
            };
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let loader_data_dir = {
                use std::os::fd::AsRawFd;
                format!("/proc/self/fd/{}", data_dir_handle.as_raw_fd())
            };
            #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
            let loader_data_dir = data_dir.clone();
            #[cfg(not(unix))]
            let loader_data_dir = data_dir.clone();
            let wal_path = Path::new(&loader_data_dir).join("state.wal");
            let snapshot_path = Path::new(&snapshot);
            let genesis_path = Path::new(&genesis);
            let legacy_path = Path::new(&legacy_validator_set);
            let before = [
                (
                    "state_wal",
                    recovery_read_only_input(&wal_path, "legacy state WAL")?,
                ),
                (
                    "snapshot",
                    recovery_read_only_input(snapshot_path, "legacy snapshot")?,
                ),
                (
                    "genesis",
                    recovery_read_only_input(genesis_path, "recovery genesis")?,
                ),
                (
                    "legacy_validator_set",
                    recovery_read_only_input(legacy_path, "legacy validator set")?,
                ),
            ];
            for (label, observed, expected) in [
                (
                    "state WAL",
                    &before[0].1,
                    expected_state_wal_sha256.as_str(),
                ),
                ("snapshot", &before[1].1, expected_snapshot_sha256.as_str()),
                ("genesis", &before[2].1, expected_genesis_sha256.as_str()),
                (
                    "legacy validator set",
                    &before[3].1,
                    expected_legacy_validator_set_sha256.as_str(),
                ),
            ] {
                require_recovery_input_hash(observed, expected, label)?;
            }
            let (_, network) = recovery_network_from_genesis(&genesis, 1, 1)?;
            let legacy_validators = load_legacy_recovery_validator_file(&legacy_validator_set)?;
            let state = StateDB::load_legacy_recovery_export_source(
                &loader_data_dir,
                network.genesis_hash,
                allow_unbound_legacy_wal,
                &snapshot,
                &legacy_validators,
            )?;
            let block = exact_legacy_inspection_block(&state, height)?;
            let after = [
                (
                    "state_wal",
                    recovery_read_only_input(&wal_path, "legacy state WAL")?,
                ),
                (
                    "snapshot",
                    recovery_read_only_input(snapshot_path, "legacy snapshot")?,
                ),
                (
                    "genesis",
                    recovery_read_only_input(genesis_path, "recovery genesis")?,
                ),
                (
                    "legacy_validator_set",
                    recovery_read_only_input(legacy_path, "legacy validator set")?,
                ),
            ];
            ensure!(
                before == after,
                "a recovery inspection input changed during legacy replay"
            );
            ensure!(
                data_dir_projection == recovery_metadata_projection(&data_dir_handle.metadata()?)?
                    && data_dir_projection
                        == recovery_metadata_projection(&std::fs::symlink_metadata(
                            data_dir_path
                        )?)?,
                "legacy data directory identity changed during replay"
            );
            let mut input_roots = before
                .into_iter()
                .map(|(name, input)| Ok((name.to_string(), serde_json::to_value(input)?)))
                .collect::<Result<std::collections::BTreeMap<_, _>>>()?;
            input_roots.insert(
                "data_dir".to_string(),
                serde_json::to_value(data_dir_input)?,
            );
            let output = std::collections::BTreeMap::from([
                (
                    "block_hash".to_string(),
                    serde_json::Value::String(block.hash.to_hex()),
                ),
                ("height".to_string(), serde_json::Value::from(height)),
                (
                    "input_roots".to_string(),
                    serde_json::to_value(input_roots)?,
                ),
                (
                    "schema".to_string(),
                    serde_json::Value::String(
                        "arc.recovery.legacy-block-inspection.v1".to_string(),
                    ),
                ),
                (
                    "state_root".to_string(),
                    serde_json::Value::String(block.header.state_root.to_hex()),
                ),
            ]);
            println!("{}", serde_json::to_string(&output)?);
            Ok(())
        }
        RecoveryCommand::InspectLegacyDagRound { dag_wal_dir } => {
            inspect_legacy_dag_round(&dag_wal_dir)
        }
        RecoveryCommand::CaptureLegacySource {
            data_dir,
            snapshot,
            genesis,
            legacy_validator_set,
            output_data_dir,
            expected_snapshot_sha256,
            expected_genesis_sha256,
            expected_legacy_validator_set_sha256,
            durable_wal_boundary_plan,
            expected_durable_wal_boundary_plan_sha256,
            allow_unbound_legacy_wal,
        } => {
            let data_dir_path = Path::new(&data_dir);
            let output_dir = Path::new(&output_data_dir);
            ensure!(
                data_dir_path.is_absolute() && output_dir.is_absolute(),
                "legacy source and fixed output directories must be absolute"
            );
            ensure!(
                !output_dir.exists() && std::fs::symlink_metadata(output_dir).is_err(),
                "fixed legacy source output already exists"
            );
            let output_parent = output_dir
                .parent()
                .context("fixed legacy source output has no parent")?;
            let canonical_source = std::fs::canonicalize(data_dir_path)
                .context("failed to canonicalize legacy source directory")?;
            let canonical_output_parent = std::fs::canonicalize(output_parent)
                .context("failed to canonicalize fixed legacy source parent")?;
            ensure!(
                canonical_output_parent != canonical_source
                    && !canonical_output_parent.starts_with(&canonical_source),
                "fixed legacy source output must be outside the live source directory"
            );

            let data_dir_metadata = std::fs::symlink_metadata(data_dir_path)
                .with_context(|| format!("failed to stat legacy data directory {data_dir}"))?;
            ensure!(
                data_dir_metadata.is_dir() && !data_dir_metadata.file_type().is_symlink(),
                "legacy data directory is not a regular no-follow directory"
            );
            let data_dir_handle =
                arc_crypto::secret_file::open_owned_nofollow_directory(data_dir_path)
                    .with_context(|| {
                        format!("failed to no-follow open data directory {data_dir}")
                    })?;
            let data_dir_open_metadata = data_dir_handle
                .metadata()
                .context("failed to inspect open legacy data directory")?;
            let data_dir_projection = recovery_metadata_projection(&data_dir_open_metadata)?;
            ensure!(
                data_dir_projection == recovery_metadata_projection(&data_dir_metadata)?,
                "legacy data directory pathname changed before its no-follow open"
            );
            ensure!(
                data_dir_projection.3 == 0
                    && data_dir_projection.4 == 0
                    && data_dir_projection.2 & 0o022 == 0,
                "legacy data directory ownership/mode is unsafe"
            );
            let source_data_dir = recovery_directory_input(&data_dir_open_metadata)?;
            #[cfg(any(target_os = "linux", target_os = "android"))]
            let loader_data_dir = {
                use std::os::fd::AsRawFd;
                format!("/proc/self/fd/{}", data_dir_handle.as_raw_fd())
            };
            #[cfg(not(any(target_os = "linux", target_os = "android")))]
            let loader_data_dir = data_dir.clone();

            let source_wal_path = Path::new(&loader_data_dir).join("state.wal");
            let source_wal_path_metadata = std::fs::symlink_metadata(&source_wal_path)
                .context("failed to stat live legacy state WAL")?;
            ensure!(
                source_wal_path_metadata.is_file()
                    && !source_wal_path_metadata.file_type().is_symlink(),
                "live legacy state WAL is not a regular no-follow file"
            );
            let mut wal_options = OpenOptions::new();
            wal_options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                wal_options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
            }
            let mut source_wal_handle = wal_options
                .open(&source_wal_path)
                .context("failed to no-follow open live legacy state WAL")?;
            let source_wal_metadata = source_wal_handle
                .metadata()
                .context("failed to inspect held live legacy state WAL")?;
            let source_wal_projection = recovery_metadata_projection(&source_wal_metadata)?;
            ensure!(
                source_wal_projection == recovery_metadata_projection(&source_wal_path_metadata)?,
                "live legacy state WAL pathname changed before its no-follow open"
            );
            ensure!(
                source_wal_projection.3 == 0
                    && source_wal_projection.4 == 0
                    && source_wal_projection.5 == 1
                    && source_wal_projection.2 & 0o022 == 0
                    && source_wal_metadata.len() > 0,
                "live legacy state WAL ownership/mode/identity is unsafe"
            );
            let source_wal_initial_bytes = source_wal_metadata.len();

            let snapshot_path = Path::new(&snapshot);
            let genesis_path = Path::new(&genesis);
            let legacy_path = Path::new(&legacy_validator_set);
            let source_snapshot = recovery_read_only_input(snapshot_path, "live legacy snapshot")?;
            let genesis_input = recovery_read_only_input(genesis_path, "recovery genesis")?;
            let legacy_input = recovery_read_only_input(legacy_path, "legacy validator set")?;
            require_recovery_input_hash(
                &source_snapshot,
                &expected_snapshot_sha256,
                "live legacy snapshot",
            )?;
            require_recovery_input_hash(
                &genesis_input,
                &expected_genesis_sha256,
                "recovery genesis",
            )?;
            require_recovery_input_hash(
                &legacy_input,
                &expected_legacy_validator_set_sha256,
                "legacy validator set",
            )?;

            let durable_plan = match (
                durable_wal_boundary_plan.as_deref(),
                expected_durable_wal_boundary_plan_sha256.as_deref(),
            ) {
                (None, None) => None,
                (Some(path), Some(expected_sha256)) => {
                    let path = PathBuf::from(path);
                    let (plan, input, expectation) =
                        load_legacy_durable_wal_boundary_plan(&path, expected_sha256)?;
                    ensure!(
                        source_snapshot.sha256 == plan.source_snapshot.sha256
                            && source_snapshot.size == plan.source_snapshot.size,
                        "live legacy snapshot content differs from the durable-WAL boundary plan"
                    );
                    ensure!(
                        expected_snapshot_sha256 == plan.source_snapshot.sha256,
                        "CLI snapshot pin differs from the durable-WAL boundary plan"
                    );
                    ensure!(
                        source_wal_initial_bytes == plan.source_wal.size,
                        "live legacy WAL size differs from the durable-WAL boundary plan"
                    );
                    Some((path, plan, input, expectation))
                }
                _ => bail!(
                    "durable-WAL boundary plan path and expected SHA-256 must be supplied together"
                ),
            };

            let reviewed_exact_snapshot_inputs = durable_plan
                .as_ref()
                .filter(|(_, plan, _, _)| plan.schema == DURABLE_WAL_BOUNDARY_PLAN_SCHEMA_V2)
                .map(|(_, plan, _, _)| validate_reviewed_exact_snapshot_inputs(plan))
                .transpose()?;

            let (_, network) = recovery_network_from_genesis(&genesis, 1, 1)?;
            let legacy_validators = load_legacy_recovery_validator_file(&legacy_validator_set)?;
            let (source_state, source_report) =
                if let Some((_, plan, _, expectation)) = durable_plan.as_ref() {
                    if let Some(expectation) = expectation.as_ref() {
                        StateDB::load_legacy_recovery_export_source_from_durable_wal_with_report(
                            &loader_data_dir,
                            network.genesis_hash,
                            allow_unbound_legacy_wal,
                            &snapshot,
                            &legacy_validators,
                            expectation,
                        )?
                    } else {
                        let reviewed = plan
                            .recovery_snapshot
                            .as_ref()
                            .context("reviewed exact-snapshot plan lost its recovery snapshot")?;
                        StateDB::load_legacy_recovery_export_source_with_report(
                            &loader_data_dir,
                            network.genesis_hash,
                            allow_unbound_legacy_wal,
                            &reviewed.path,
                            &legacy_validators,
                        )?
                    }
                } else {
                    StateDB::load_legacy_recovery_export_source_with_report(
                        &loader_data_dir,
                        network.genesis_hash,
                        allow_unbound_legacy_wal,
                        &snapshot,
                        &legacy_validators,
                    )?
                };
            ensure!(
                source_report.source_wal_original_bytes >= source_wal_initial_bytes,
                "live legacy WAL shrank between its held open and snapshot-bound replay"
            );
            let source_head = exact_legacy_inspection_block(&source_state, source_state.height())?;
            let head = RecoveryCapturedHead {
                height: source_head.header.height,
                block_hash: source_head.hash.to_hex(),
                state_root: source_head.header.state_root.to_hex(),
            };
            if let Some((_, plan, _, expectation)) = durable_plan.as_ref()
                && expectation.is_none()
            {
                let reviewed = plan.recovery_snapshot.as_ref().context(
                    "reviewed exact-snapshot plan lost its recovery snapshot after replay",
                )?;
                ensure!(
                    head.height == reviewed.height
                        && head.block_hash == reviewed.block_hash
                        && head.state_root == reviewed.state_root,
                    "reviewed exact recovery snapshot selected a different legacy head"
                );
                ensure!(
                    (
                        plan.source_snapshot.height,
                        plan.source_snapshot.state_root.as_str()
                    ) != (head.height, head.state_root.as_str()),
                    "reviewed exact-snapshot exception is forbidden when the live snapshot already matches the selected head"
                );
            }
            ensure!(
                recovery_read_only_input(snapshot_path, "live legacy snapshot")? == source_snapshot
                    && recovery_read_only_input(genesis_path, "recovery genesis")? == genesis_input
                    && recovery_read_only_input(legacy_path, "legacy validator set")?
                        == legacy_input,
                "a fixed capture input changed during snapshot/WAL replay"
            );

            std::fs::create_dir(output_dir).with_context(|| {
                format!(
                    "failed to create fixed legacy source directory {}",
                    output_dir.display()
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(output_dir, std::fs::Permissions::from_mode(0o700))?;
            }
            sync_directory(output_parent)?;
            let fixed_wal_path = output_dir.join("state.wal");
            let (fixed_wal, copy_observed_bytes) = recovery_copy_exact_wal_prefix(
                &mut source_wal_handle,
                source_wal_projection,
                source_report.source_wal_accepted_prefix_bytes,
                &fixed_wal_path,
            )?;
            ensure!(
                copy_observed_bytes >= source_report.source_wal_original_bytes,
                "live legacy WAL did not remain append-only after snapshot-bound replay"
            );
            let fixed_snapshot_path = output_dir.join("state.snapshot.lz4");
            let (fixed_snapshot, durable_artifacts) = if let Some((
                plan_path,
                plan,
                source_plan,
                _,
            )) = durable_plan.as_ref()
            {
                ensure!(
                    source_report.source_wal_original_bytes == plan.source_wal.size
                        && source_report.source_wal_accepted_prefix_bytes == plan.source_wal.size
                        && source_report.source_wal_quarantined_tail_bytes == 0
                        && source_report.source_wal_tail_reason == "none",
                    "durable-WAL source does not exactly match the plan's complete final boundary"
                );
                ensure!(
                    fixed_wal.size == plan.source_wal.size
                        && fixed_wal.sha256 == plan.source_wal.sha256,
                    "fixed durable WAL content differs from the exact plan"
                );
                let preserved_source_snapshot = recovery_copy_input_create_new(
                    snapshot_path,
                    &output_dir.join("source.snapshot.inconsistent.lz4"),
                    "inconsistent source snapshot evidence",
                    &plan.source_snapshot.sha256,
                )?;
                let fixed_plan = recovery_copy_input_create_new(
                    plan_path,
                    &output_dir.join("durable-wal-boundary.plan.json"),
                    "durable-WAL boundary plan",
                    &source_plan.sha256,
                )?;
                let fixed_snapshot = recovery_write_replay_derived_snapshot_create_new(
                    &source_state,
                    source_report.source_wal_selected_checkpoint_sequence,
                    &fixed_snapshot_path,
                )?;
                (
                    fixed_snapshot,
                    Some((
                        source_plan.clone(),
                        fixed_plan,
                        plan.clone(),
                        preserved_source_snapshot,
                    )),
                )
            } else {
                (
                    recovery_copy_input_create_new(
                        snapshot_path,
                        &fixed_snapshot_path,
                        "legacy snapshot",
                        &expected_snapshot_sha256,
                    )?,
                    None,
                )
            };
            let fixed_binding = recovery_write_create_new(
                &output_dir.join("genesis.network-hash"),
                format!("{}\n", network.genesis_hash.to_hex()).as_bytes(),
                "fixed genesis binding",
            )?;
            sync_directory(output_dir)?;

            let (fixed_state, fixed_report) =
                StateDB::load_legacy_recovery_export_source_with_report(
                    output_dir,
                    network.genesis_hash,
                    false,
                    &fixed_snapshot_path,
                    &legacy_validators,
                )?;
            let fixed_head = exact_legacy_inspection_block(&fixed_state, fixed_state.height())?;
            ensure!(
                fixed_head.header.height == head.height
                    && fixed_head.hash.to_hex() == head.block_hash
                    && fixed_head.header.state_root.to_hex() == head.state_root,
                "strict fixed-pair replay selected a different canonical head"
            );
            ensure!(
                fixed_report.source_wal_original_bytes == fixed_wal.size
                    && fixed_report.source_wal_accepted_prefix_bytes == fixed_wal.size
                    && fixed_report.source_wal_quarantined_tail_bytes == 0
                    && fixed_report.source_wal_tail_reason == "none",
                "strict fixed-pair replay did not accept every copied WAL byte"
            );

            ensure!(
                data_dir_projection == recovery_metadata_projection(&data_dir_handle.metadata()?)?
                    && data_dir_projection
                        == recovery_metadata_projection(&std::fs::symlink_metadata(
                            data_dir_path,
                        )?)?,
                "legacy source data directory identity changed during capture"
            );
            let final_source_wal_projection =
                recovery_metadata_projection(&source_wal_handle.metadata()?)?;
            ensure!(
                (
                    final_source_wal_projection.0,
                    final_source_wal_projection.1,
                    final_source_wal_projection.2,
                    final_source_wal_projection.3,
                    final_source_wal_projection.4,
                    final_source_wal_projection.5,
                ) == (
                    source_wal_projection.0,
                    source_wal_projection.1,
                    source_wal_projection.2,
                    source_wal_projection.3,
                    source_wal_projection.4,
                    source_wal_projection.5,
                ),
                "legacy source WAL identity changed during capture"
            );
            ensure!(
                recovery_read_only_input(snapshot_path, "live legacy snapshot")? == source_snapshot
                    && recovery_read_only_input(genesis_path, "recovery genesis")? == genesis_input
                    && recovery_read_only_input(legacy_path, "legacy validator set")?
                        == legacy_input,
                "a fixed capture input changed before content seal"
            );
            if let Some((plan_path, _, source_plan, _)) = durable_plan.as_ref() {
                ensure!(
                    recovery_read_only_input(
                        plan_path,
                        "durable-WAL boundary plan final capture recheck"
                    )? == *source_plan,
                    "durable-WAL boundary plan changed before content seal"
                );
            }
            if let Some((snapshot_input, receipt_input)) = reviewed_exact_snapshot_inputs.as_ref() {
                let reviewed = durable_plan
                    .as_ref()
                    .and_then(|(_, plan, _, _)| plan.recovery_snapshot.as_ref())
                    .context("reviewed exact-snapshot plan disappeared before content seal")?;
                ensure!(
                    recovery_read_only_input(
                        Path::new(&reviewed.path),
                        "reviewed exact snapshot content-seal recheck",
                    )? == *snapshot_input
                        && recovery_read_only_input(
                            Path::new(&reviewed.source_receipt.path),
                            "reviewed exact-snapshot receipt content-seal recheck",
                        )? == *receipt_input,
                    "reviewed exact-snapshot evidence changed before content seal"
                );
            }

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(output_dir, std::fs::Permissions::from_mode(0o500))?;
            }
            sync_directory(output_dir)?;
            sync_directory(output_parent)?;
            let fixed_dir_metadata = std::fs::symlink_metadata(output_dir)?;
            ensure!(
                fixed_dir_metadata.is_dir() && !fixed_dir_metadata.file_type().is_symlink(),
                "fixed legacy source directory is not a no-follow directory"
            );
            let fixed_pair = RecoveryFixedSourcePair {
                data_dir: recovery_directory_input(&fixed_dir_metadata)?,
                state_wal: recovery_read_only_input(&fixed_wal_path, "fixed legacy WAL")?,
                snapshot: recovery_read_only_input(&fixed_snapshot_path, "fixed legacy snapshot")?,
                genesis_binding: recovery_read_only_input(
                    &output_dir.join("genesis.network-hash"),
                    "fixed genesis binding",
                )?,
                strict_replay: true,
            };
            ensure!(
                fixed_pair.state_wal == fixed_wal
                    && fixed_pair.snapshot == fixed_snapshot
                    && fixed_pair.genesis_binding == fixed_binding,
                "fixed pair changed while its directory was sealed"
            );
            let durable_wal_boundary = durable_artifacts
                .map(
                    |(source_plan, fixed_plan, plan, preserved_source_snapshot)| {
                        ensure!(
                            preserved_source_snapshot.sha256 == source_snapshot.sha256
                                && preserved_source_snapshot.size == source_snapshot.size,
                            "preserved inconsistent snapshot differs from its source evidence"
                        );
                        ensure!(
                            fixed_plan.sha256 == source_plan.sha256
                                && fixed_plan.size == source_plan.size,
                            "fixed durable-WAL boundary plan differs from its source"
                        );
                        Ok::<_, anyhow::Error>(RecoveryDurableWalBoundaryCapture {
                            source_plan,
                            fixed_plan,
                            plan,
                            selected_boundary: RecoverySelectedDurableWalBoundary {
                                height: head.height,
                                block_hash: head.block_hash.clone(),
                                state_root: head.state_root.clone(),
                                checkpoint_sequence: source_report
                                    .source_wal_selected_checkpoint_sequence,
                            },
                            preserved_source_snapshot,
                            replay_derived_snapshot: fixed_pair.snapshot.clone(),
                        })
                    },
                )
                .transpose()?;
            let captured_at_unix_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .context("host clock is before the Unix epoch")?
                .as_millis()
                .try_into()
                .context("Unix timestamp exceeds u64")?;
            let receipt = LegacySourceCaptureReceipt {
                schema: if durable_wal_boundary.is_some() {
                    "arc.recovery.live-legacy-source-capture.v2"
                } else {
                    "arc.recovery.live-legacy-source-capture.v1"
                }
                .to_string(),
                captured_at_unix_ms,
                head,
                source_data_dir,
                source_wal_prefix: RecoverySourceWalPrefix {
                    device: source_wal_projection.0,
                    inode: source_wal_projection.1,
                    mode: source_wal_projection.2,
                    uid: source_wal_projection.3,
                    gid: source_wal_projection.4,
                    nlink: source_wal_projection.5,
                    loader_observed_bytes: source_report.source_wal_original_bytes,
                    copy_observed_bytes,
                    accepted_prefix_bytes: source_report.source_wal_accepted_prefix_bytes,
                    accepted_prefix_sha256: fixed_pair.state_wal.sha256.clone(),
                    quarantined_suffix_bytes_at_loader: source_report
                        .source_wal_quarantined_tail_bytes,
                    loader_tail_reason: source_report.source_wal_tail_reason,
                },
                source_snapshot,
                genesis: genesis_input,
                legacy_validator_set: legacy_input,
                fixed_pair,
                allow_unbound_legacy_wal,
                durable_wal_boundary,
            };
            println!("{}", serde_json::to_string(&receipt)?);
            Ok(())
        }
        RecoveryCommand::Export {
            data_dir,
            snapshot,
            genesis,
            validator_public_keys,
            legacy_validator_set,
            output,
            source_consensus_round,
            recovery_epoch,
            validator_set_id,
            created_at_unix_ms,
            allow_unbound_legacy_wal,
        } => {
            let (genesis, network) =
                recovery_network_from_genesis(&genesis, recovery_epoch, validator_set_id)?;
            let validators = load_recovery_validator_file(&validator_public_keys)?;
            let legacy_validators = load_legacy_recovery_validator_file(&legacy_validator_set)?;
            let mut public_set: Vec<_> = validators
                .iter()
                .map(|validator| (validator.address, validator.stake))
                .collect();
            public_set.sort_by_key(|entry| entry.0.0);
            let mut approved_set = network.validators.clone();
            approved_set.sort_by_key(|entry| entry.0.0);
            ensure!(
                public_set == approved_set,
                "validator public-key file addresses/stakes differ from the complete genesis set"
            );
            let (state, source_wal) = StateDB::load_legacy_recovery_export_source_with_report(
                &data_dir,
                network.genesis_hash,
                allow_unbound_legacy_wal,
                &snapshot,
                &legacy_validators,
            )?;
            let created_at_unix_ms = created_at_unix_ms.unwrap_or(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .context("host clock is before the Unix epoch")?
                    .as_millis()
                    .try_into()
                    .context("Unix timestamp exceeds u64")?,
            );
            let checkpoint = arc_state::recovery::ArcCheckpoint::export_unsigned(
                &state,
                arc_state::recovery::RecoveryExportSpec {
                    chain_id: genesis.chain.chain_id,
                    genesis_hash: network.genesis_hash,
                    source_consensus_round,
                    recovery_epoch,
                    validator_set_id,
                    validators,
                    community_rewards_v1_activation_height: network
                        .community_rewards_v1_activation_height,
                    created_at_unix_ms,
                },
            )?;
            checkpoint.verify_content()?;
            checkpoint.write_to(&output)?;
            print_recovery_summary(&checkpoint, "EXPORTED_UNSIGNED", Some(&source_wal))
        }
        RecoveryCommand::Sign {
            checkpoint,
            genesis,
            approved_manifest_hash,
            validator_key_file,
            output,
            recovery_epoch,
            validator_set_id,
        } => {
            let mut checkpoint = arc_state::recovery::ArcCheckpoint::read_from(checkpoint)?;
            let trust = recovery_trust(
                &genesis,
                &approved_manifest_hash,
                recovery_epoch,
                validator_set_id,
            )?;
            checkpoint.verify_candidate(&trust)?;
            let keypair = validator_identity::load_ed25519_keyfile(Path::new(&validator_key_file))?;
            checkpoint.add_signature(&keypair)?;
            checkpoint.write_to(&output)?;
            print_recovery_summary(&checkpoint, "SIGNED_CANDIDATE", None)
        }
        RecoveryCommand::Verify {
            checkpoint,
            genesis,
            approved_manifest_hash,
            recovery_epoch,
            validator_set_id,
        } => {
            let checkpoint = arc_state::recovery::ArcCheckpoint::read_from(checkpoint)?;
            let trust = recovery_trust(
                &genesis,
                &approved_manifest_hash,
                recovery_epoch,
                validator_set_id,
            )?;
            checkpoint.verify(&trust)?;
            print_recovery_summary(&checkpoint, "VERIFIED_QUORUM", None)
        }
        RecoveryCommand::VerifyDescriptor {
            descriptor,
            genesis,
        } => recovery_descriptor::verify_and_print(Path::new(&descriptor), Path::new(&genesis)),
        RecoveryCommand::Import {
            checkpoint,
            data_dir,
            genesis,
            approved_manifest_hash,
            recovery_epoch,
            validator_set_id,
        } => {
            let (_, network) =
                recovery_network_from_genesis(&genesis, recovery_epoch, validator_set_id)?;
            let approved_manifest_hash =
                parse_recovery_hash("approved_manifest_hash", &approved_manifest_hash)?;
            let state = StateDB::with_genesis_persistent_recovery(
                &[],
                &data_dir,
                network,
                Some(arc_state::recovery::RecoveryImport {
                    checkpoint_path: checkpoint.into(),
                    approved_manifest_hash,
                }),
            )?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "status": "ACTIVATED",
                    "height": state.height(),
                    "recovery_epoch": state.recovery_context().map(|context| context.recovery_epoch),
                    "validator_set_id": state.recovery_context().map(|context| context.validator_set_id),
                    "manifest_hash": state.recovery_manifest_hash().map(|hash| format!("0x{}", hash.to_hex())),
                    "state_root": format!("0x{}", state.get_state_root().to_hex()),
                    "data_dir": data_dir,
                }))?
            );
            Ok(())
        }
    }
}

async fn run_operator_command(command: OperatorCommand) -> Result<()> {
    match command {
        OperatorCommand::CommunityShardWorker(args) => community_shard_cli::run(args).await,
        OperatorCommand::NativeAssignmentPolicy {
            row_workers,
            low_residency,
        } => {
            println!(
                "{}",
                serde_json::to_string_pretty(&native_assignment_policy_report(
                    row_workers.as_deref(),
                    low_residency,
                )?)?
            );
            Ok(())
        }
        OperatorCommand::LegacyRetirement { command } => legacy_retirement::run(command),
        OperatorCommand::Recovery { command } => run_recovery_operator_command(command),
        OperatorCommand::Archive {
            command:
                ArchiveCommand::Serve {
                    archive_manifest,
                    complete,
                    inventory,
                    binding_index,
                    binding,
                    checkpoint,
                    expected_archive_manifest_sha256,
                    expected_complete_sha256,
                    node,
                    listen,
                    listen_unix,
                },
        } => {
            let archive_listen = match (listen, listen_unix) {
                (Some(address), None) => {
                    arc_node::legacy_archive::LegacyArchiveListen::Tcp(address)
                }
                #[cfg(unix)]
                (None, Some(path)) => arc_node::legacy_archive::LegacyArchiveListen::Unix(path),
                #[cfg(not(unix))]
                (None, Some(_path)) => anyhow::bail!("--listen-unix requires a Unix host"),
                _ => anyhow::bail!("select exactly one archive listener"),
            };
            arc_node::legacy_archive::serve(
                arc_node::legacy_archive::LegacyArchiveSpec {
                    archive_manifest: archive_manifest.into(),
                    complete: complete.into(),
                    inventory: inventory.into(),
                    binding_index: binding_index.into(),
                    checkpoint: checkpoint.into(),
                    binding: binding.into(),
                    expected_archive_manifest_sha256,
                    expected_complete_sha256,
                    node,
                },
                archive_listen,
            )
            .await
        }
    }
}

fn native_assignment_policy_report(
    row_workers: Option<&std::path::Path>,
    low_residency: bool,
) -> Result<serde_json::Value> {
    let config = row_workers
        .map(arc_node::row_cohort::RowCohortConfig::load)
        .transpose()
        .map_err(|error| anyhow::anyhow!(error))?;
    let assignment =
        arc_node::native_inference::runtime_assignment_hash(config.as_ref(), low_residency)?;
    Ok(serde_json::json!({
        "format": "arc.native-assignment-policy-report.v1",
        "assignment_hash": assignment.to_hex(),
        "mode": if config.as_ref().is_some_and(|c| c.partial_rows.is_some()) { "private-fixed-resident-rows-canonical-checks-v1" }
            else if low_residency { "private-row-remote-only-strict-v1" }
            else if config.is_some() { "private-row-resident-with-local-fallback-v1" }
            else { "local-canonical-i8-v1" },
        "assignment_certificate_version": config.as_ref().map(|c| if c.partial_rows.is_some() { 3 } else { 2 }),
        "max_workers": config.as_ref().map(|c| c.max_workers),
        "duplicate_per_mille": config.as_ref().map(|c| c.duplicate_per_mille),
        "spot_rows_per_stage": config.as_ref().map(|c| c.spot_rows_per_stage),
        "qualified": false,
        "note": "Computed configuration identity only. Does not activate, approve, qualify, or establish worker readiness."
    }))
}

fn discover_matching_model(candidates: Vec<String>, expected_sha: &str) -> Option<String> {
    for path in candidates {
        if !std::path::Path::new(&path).is_file() {
            continue;
        }
        match sha256_of(&path) {
            Some(digest) if digest == expected_sha => return Some(path),
            Some(digest) => tracing::warn!(
                path = %path,
                expected_sha,
                actual_sha = %digest,
                "ignoring auto-discovered GGUF with the wrong artifact identity"
            ),
            None => tracing::warn!(
                path = %path,
                "ignoring auto-discovered GGUF because it could not be hashed"
            ),
        }
    }
    None
}

fn auto_discover_model() -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    let candidates = vec![
        "./llama2-7b.gguf".to_string(),
        "./llama-2-7b.Q4_K_M.gguf".to_string(),
        format!("{}/.arc-models/llama2-7b.gguf", home),
        format!("{}/.arc-models/llama-2-7b.Q4_K_M.gguf", home),
        "/opt/arc/llama2-7b.gguf".to_string(),
        "/var/lib/arc/llama2-7b.gguf".to_string(),
    ];
    discover_matching_model(candidates, TESTNET_MODEL_SHA256)
}

fn sha256_of(path: &str) -> Option<String> {
    sha256_of_with_shutdown(path, None)
}

fn sha256_of_with_shutdown(
    path: &str,
    shutdown_requested: Option<&std::sync::atomic::AtomicBool>,
) -> Option<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let file = std::fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::with_capacity(1024 * 1024, file);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1024 * 1024];
    loop {
        if shutdown_requested
            .is_some_and(|requested| requested.load(std::sync::atomic::Ordering::SeqCst))
        {
            return None;
        }
        let read = reader.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(hex::encode(hasher.finalize()))
}

const TESTNET_MODEL_SHA256: &str =
    "08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa";

const DEFAULT_MODEL_SOURCES: &[&str] = &[
    "https://huggingface.co/TheBloke/Llama-2-7B-Chat-GGUF/resolve/191239b3e26b2882fb562ffccdd1cf0f65402adb/llama-2-7b-chat.Q4_K_M.gguf",
];

fn hf_lfs_pointer_sha(url: &str) -> Option<String> {
    let raw_url = url.replace("/resolve/", "/raw/");
    if raw_url == url {
        return None;
    }
    let out = std::process::Command::new("curl")
        .args(["-sLf", "--max-time", "10", &raw_url])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8(out.stdout).ok()?;
    for line in body.lines() {
        if let Some(sha) = line.strip_prefix("oid sha256:") {
            return Some(sha.trim().to_string());
        }
    }
    None
}

async fn download_and_verify(
    url: &str,
    tmp: &str,
    expected_sha: &str,
    shutdown_requested: &std::sync::atomic::AtomicBool,
) -> bool {
    let mut child = match tokio::process::Command::new("curl")
        .args([
            "-fL",
            "--retry",
            "5",
            "--retry-delay",
            "5",
            "-C",
            "-",
            "-o",
            tmp,
            url,
        ])
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let status = loop {
        if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            tracing::info!("auto-download interrupted by node shutdown request");
            return false;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            Err(_) => return false,
        }
    };
    if !status {
        return false;
    }
    let got = sha256_of_with_shutdown(tmp, Some(shutdown_requested)).unwrap_or_default();
    if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
        return false;
    }
    if got != expected_sha {
        tracing::warn!(
            "  sha mismatch from {} (got {}); discarding partial",
            url,
            got
        );
        let _ = std::fs::remove_file(tmp);
        return false;
    }
    true
}

async fn auto_download_model(shutdown_requested: &std::sync::atomic::AtomicBool) -> Option<String> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    let target_dir = format!("{}/.arc-models", home);
    let target = format!("{}/llama2-7b.gguf", target_dir);

    if std::path::Path::new(&target).is_file() {
        match sha256_of_with_shutdown(&target, Some(shutdown_requested)) {
            Some(digest) if digest == TESTNET_MODEL_SHA256 => return Some(target),
            Some(digest) => tracing::warn!(
                path = %target,
                expected_sha = TESTNET_MODEL_SHA256,
                actual_sha = %digest,
                "existing default model has the wrong digest; move it aside before retrying auto-download"
            ),
            None => tracing::warn!(
                path = %target,
                "existing default model could not be hashed; move it aside before retrying auto-download"
            ),
        }
        return None;
    }
    if let Err(e) = std::fs::create_dir_all(&target_dir) {
        tracing::warn!("auto-download: cannot create {}: {}", target_dir, e);
        return None;
    }
    let tmp = format!("{}.partial", target);

    let sources: Vec<String> = std::env::var("ARC_MODEL_URL")
        .ok()
        .map(|s| {
            s.split(',')
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| {
            DEFAULT_MODEL_SOURCES
                .iter()
                .map(|s| s.to_string())
                .collect()
        });

    tracing::info!(
        "--community: searching {} model source(s) for sha {} (~4.08 GB)",
        sources.len(),
        TESTNET_MODEL_SHA256
    );
    tracing::info!("  target: {}", target);

    for url in &sources {
        if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        tracing::info!("--community: trying {}", url);

        if let Some(remote_sha) = hf_lfs_pointer_sha(url) {
            if remote_sha != TESTNET_MODEL_SHA256 {
                tracing::warn!(
                    "  LFS sha {} != expected {} — skipping this source",
                    remote_sha,
                    TESTNET_MODEL_SHA256
                );
                continue;
            }
            tracing::info!("  LFS sha pre-check OK ({})", remote_sha);
        }

        if download_and_verify(url, &tmp, TESTNET_MODEL_SHA256, shutdown_requested).await {
            if let Err(e) = std::fs::rename(&tmp, &target) {
                tracing::warn!("  rename {} -> {} failed: {}", tmp, target, e);
                continue;
            }
            tracing::info!(
                "--community: downloaded + sha-verified model at {} (sha256 {})",
                target,
                TESTNET_MODEL_SHA256
            );
            return Some(target);
        }
    }

    tracing::warn!(
        "auto-download: all {} source(s) failed. To add a mirror set \
         ARC_MODEL_URL=<url1[,url2,...]> and retry; the URL must serve a \
         file whose sha256 == {}.",
        sources.len(),
        TESTNET_MODEL_SHA256
    );
    None
}

fn detect_ram_mb() -> u64 {
    if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
        for line in meminfo.lines() {
            if line.starts_with("MemTotal:")
                && let Some(kb) = line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u64>().ok())
            {
                return kb / 1024;
            }
        }
    }
    8192
}

fn public_node_name(cli: &Cli) -> String {
    if let Some(n) = cli.node_name.as_deref() {
        let n = n.trim();
        if !n.is_empty() {
            return n.to_string();
        }
    }
    let hostname = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown-host".to_string());
    let public_metadata = format!("{}|{}|{}|{}", hostname, cli.rpc, cli.p2p_port, cli.data_dir);
    let digest = arc_crypto::hash_bytes(public_metadata.as_bytes());
    format!("arc-{}", &hex::encode(digest.0)[..8])
}

fn community_worker_batched_prefill_default(stake: u64, setting: Option<&str>) -> bool {
    stake == 0 && setting != Some("0")
}

fn community_registration_name(
    worker_id: &str,
    requested: Option<&str>,
) -> (String, Option<&'static str>) {
    let Some(requested) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return (rpc::community_default_public_name(worker_id), None);
    };
    let public_name = rpc::community_public_name(worker_id, requested);
    if public_name == requested {
        return (public_name, None);
    }
    let reason = rpc::validate_community_nickname(requested)
        .err()
        .unwrap_or("nickname has the shape of another worker's default label");
    (public_name, Some(reason))
}

#[derive(Clone, Copy, Debug)]
struct ValidatorHttpAudience {
    target_validator: Hash256,
    transaction_domain: Option<Hash256>,
}

fn parse_validator_http_audience_hash(value: &str, field: &str) -> Result<Hash256> {
    Hash256::from_hex(value.strip_prefix("0x").unwrap_or(value))
        .map_err(|error| anyhow::anyhow!("invalid {field}: {error}"))
}

async fn fetch_validator_http_audience(
    client: &reqwest::Client,
    rpc_base: &str,
) -> Result<ValidatorHttpAudience> {
    let info = client
        .get(format!("{rpc_base}/network/info"))
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .with_context(|| format!("GET validator HTTP audience from {rpc_base}"))?
        .error_for_status()
        .with_context(|| format!("validator {rpc_base} has no audience metadata"))?
        .json::<serde_json::Value>()
        .await
        .context("decode validator HTTP audience")?;
    let target_validator = info
        .get("validator_address")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("validator omitted validator_address"))
        .and_then(|value| parse_validator_http_audience_hash(value, "validator_address"))?;
    ensure!(
        target_validator != Hash256::ZERO,
        "validator HTTP audience cannot be the zero address"
    );
    let transaction_domain = match info.get("transaction_domain") {
        Some(serde_json::Value::String(value)) => Some(parse_validator_http_audience_hash(
            value,
            "validator transaction_domain",
        )?),
        Some(serde_json::Value::Null) | None => None,
        Some(_) => {
            return Err(anyhow::anyhow!("validator transaction_domain is malformed"));
        }
    };
    if info
        .get("recovery_active")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        && transaction_domain.is_none()
    {
        bail!("recovery validator omitted its required transaction_domain");
    }
    Ok(ValidatorHttpAudience {
        target_validator,
        transaction_domain,
    })
}

async fn post_signed_shard_announcement(
    client: &reqwest::Client,
    rpc_base: &str,
    shard: &rpc::ShardInfo,
    keypair: &arc_crypto::KeyPair,
    audience: ValidatorHttpAudience,
) -> Result<()> {
    let signed = rpc::sign_validator_shard_announcement(
        shard.clone(),
        keypair,
        audience.target_validator,
        audience.transaction_domain,
    )
    .map_err(anyhow::Error::msg)
    .context("sign validator shard announcement")?;
    let response = client
        .post(format!("{rpc_base}{}", rpc::SHARD_ANNOUNCE_PATH))
        .json(&signed)
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .with_context(|| format!("POST authenticated shard announcement to {rpc_base}"))?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let reason: String = body.chars().take(300).collect();
        bail!(
            "validator {rpc_base} rejected shard announcement: HTTP {status}: {}",
            if reason.trim().is_empty() {
                "(no reason given)"
            } else {
                reason.trim()
            }
        );
    }
    Ok(())
}

const SHARD_ANNOUNCEMENT_STARTUP_DELAY_SECS: u64 = 3;
const SHARD_ANNOUNCEMENT_INTERVAL_SECS: u64 = 15;

async fn wait_for_optional_runtime_shutdown(
    receiver: &mut Option<tokio::sync::watch::Receiver<bool>>,
) {
    let Some(receiver) = receiver.as_mut() else {
        std::future::pending::<()>().await;
        return;
    };
    loop {
        if *receiver.borrow_and_update() {
            return;
        }
        if receiver.changed().await.is_err() {
            return;
        }
    }
}

async fn sleep_or_runtime_shutdown(
    receiver: &mut Option<tokio::sync::watch::Receiver<bool>>,
    duration: std::time::Duration,
) -> bool {
    tokio::select! {
        biased;
        _ = wait_for_optional_runtime_shutdown(receiver) => true,
        _ = tokio::time::sleep(duration) => false,
    }
}

async fn wait_for_any_runtime_shutdown(
    primary: &mut Option<tokio::sync::watch::Receiver<bool>>,
    secondary: &mut Option<tokio::sync::watch::Receiver<bool>>,
) {
    tokio::select! {
        biased;
        () = wait_for_optional_runtime_shutdown(primary) => {}
        () = wait_for_optional_runtime_shutdown(secondary) => {}
    }
}

async fn sleep_or_any_runtime_shutdown(
    primary: &mut Option<tokio::sync::watch::Receiver<bool>>,
    secondary: &mut Option<tokio::sync::watch::Receiver<bool>>,
    duration: std::time::Duration,
) -> bool {
    tokio::select! {
        biased;
        () = wait_for_any_runtime_shutdown(primary, secondary) => true,
        () = tokio::time::sleep(duration) => false,
    }
}

#[cfg(test)]
async fn run_signed_shard_announcement_loop(
    shards: Vec<rpc::ShardInfo>,
    targets: Vec<String>,
    keypair: arc_crypto::KeyPair,
) {
    run_signed_shard_announcement_loop_inner(shards, targets, keypair, None).await;
}

async fn run_signed_shard_announcement_loop_with_shutdown(
    shards: Vec<rpc::ShardInfo>,
    targets: Vec<String>,
    keypair: arc_crypto::KeyPair,
    shutdown: tokio::sync::watch::Receiver<bool>,
) {
    run_signed_shard_announcement_loop_inner(shards, targets, keypair, Some(shutdown)).await;
}

async fn run_signed_shard_announcement_loop_inner(
    shards: Vec<rpc::ShardInfo>,
    targets: Vec<String>,
    keypair: arc_crypto::KeyPair,
    mut shutdown: Option<tokio::sync::watch::Receiver<bool>>,
) {
    if sleep_or_runtime_shutdown(
        &mut shutdown,
        std::time::Duration::from_secs(SHARD_ANNOUNCEMENT_STARTUP_DELAY_SECS),
    )
    .await
    {
        return;
    }
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            tracing::error!(%error, "Cannot build authenticated shard-announcement client");
            return;
        }
    };
    let mut audiences = std::collections::HashMap::<String, ValidatorHttpAudience>::new();
    loop {
        for rpc_base in &targets {
            let audience = if let Some(audience) = audiences.get(rpc_base).copied() {
                audience
            } else {
                match fetch_validator_http_audience(&client, rpc_base).await {
                    Ok(audience) => {
                        audiences.insert(rpc_base.clone(), audience);
                        audience
                    }
                    Err(error) => {
                        tracing::warn!(
                            %rpc_base,
                            %error,
                            "Cannot resolve authenticated shard-announcement audience"
                        );
                        continue;
                    }
                }
            };
            let mut target_succeeded = true;
            for shard in &shards {
                if let Err(error) =
                    post_signed_shard_announcement(&client, rpc_base, shard, &keypair, audience)
                        .await
                {
                    tracing::warn!(
                        %rpc_base,
                        %error,
                        "Authenticated shard announcement failed; evicting cached audience"
                    );
                    target_succeeded = false;
                    break;
                }
            }
            if !target_succeeded {
                audiences.remove(rpc_base);
            }
        }
        if sleep_or_runtime_shutdown(
            &mut shutdown,
            std::time::Duration::from_secs(SHARD_ANNOUNCEMENT_INTERVAL_SECS),
        )
        .await
        {
            return;
        }
    }
}

fn community_audience_from_network_info(
    info: &serde_json::Value,
) -> Result<(Hash256, Option<Hash256>)> {
    let target_coordinator = info
        .get("validator_address")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("coordinator omitted validator_address"))
        .and_then(|value| {
            parse_validator_http_audience_hash(value, "coordinator validator_address")
        })?;
    let transaction_domain = match info.get("transaction_domain") {
        Some(serde_json::Value::String(value)) => Some(parse_validator_http_audience_hash(
            value,
            "coordinator transaction_domain",
        )?),
        Some(serde_json::Value::Null) | None => None,
        Some(_) => {
            return Err(anyhow::anyhow!(
                "coordinator transaction_domain is malformed"
            ));
        }
    };
    if info
        .get("recovery_active")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        && transaction_domain.is_none()
    {
        return Err(anyhow::anyhow!(
            "recovery coordinator omitted its required transaction_domain"
        ));
    }
    Ok((target_coordinator, transaction_domain))
}

async fn run_community_region_probe_loop(
    targets: Vec<String>,
    keypair: arc_crypto::KeyPair,
    worker_id: String,
    mut shutdown: Option<tokio::sync::watch::Receiver<bool>>,
) {
    const FIRST_PROBE_DELAY: std::time::Duration = std::time::Duration::from_secs(60);
    const PROBE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return;
    };
    let mut delay = FIRST_PROBE_DELAY;
    loop {
        if sleep_or_runtime_shutdown(&mut shutdown, delay).await {
            return;
        }
        delay = PROBE_INTERVAL;
        let mut samples = Vec::new();
        for origin in &targets {
            if let Some(sample) = measure_community_origin_rtt(&client, origin).await {
                samples.push(sample);
            }
        }
        if samples.is_empty() {
            continue;
        }
        let report = arc_node::twin::CommunityRegionReport {
            worker_id: worker_id.clone(),
            samples,
        };
        for origin in &targets {
            match post_signed_community(
                &client,
                origin,
                arc_node::twin::COMMUNITY_REGION_PATH,
                report.clone(),
                &keypair,
                std::time::Duration::from_secs(10),
            )
            .await
            {
                Ok(response) if response.status().is_success() => {}
                Ok(response) => tracing::debug!(
                    seed = %origin,
                    status = %response.status(),
                    "coordinator did not accept the region report"
                ),
                Err(error) => tracing::debug!(seed = %origin, %error, "region report POST failed"),
            }
        }
    }
}

async fn measure_community_origin_rtt(
    client: &reqwest::Client,
    origin: &str,
) -> Option<arc_node::twin::CommunityRttSample> {
    let info = client
        .get(format!("{origin}/network/info"))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json::<serde_json::Value>()
        .await
        .ok()?;
    let (validator, _) = community_audience_from_network_info(&info).ok()?;
    let mut best: Option<u128> = None;
    for _ in 0..3 {
        let started = std::time::Instant::now();
        let healthy = client
            .get(format!("{origin}/health"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if healthy {
            let elapsed = started.elapsed().as_millis();
            best = Some(best.map_or(elapsed, |current| current.min(elapsed)));
        }
    }
    let rtt_ms = u32::try_from(best?)
        .unwrap_or(u32::MAX)
        .min(arc_node::twin::MAX_REPORTED_RTT_MS);
    Some(arc_node::twin::CommunityRttSample {
        validator: format!("0x{}", validator.to_hex()),
        rtt_ms,
    })
}

async fn post_signed_community<T: serde::Serialize>(
    client: &reqwest::Client,
    rpc_base: &str,
    path: &str,
    payload: T,
    keypair: &arc_crypto::KeyPair,
    timeout: std::time::Duration,
) -> Result<reqwest::Response> {
    let info = client
        .get(format!("{rpc_base}/network/info"))
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
        .with_context(|| format!("GET community coordinator audience from {rpc_base}"))?
        .error_for_status()
        .with_context(|| format!("community coordinator {rpc_base} has no audience metadata"))?
        .json::<serde_json::Value>()
        .await
        .context("decode community coordinator audience")?;
    let (target_coordinator, transaction_domain) = community_audience_from_network_info(&info)?;
    let signed = rpc::sign_community_request(
        path,
        payload,
        keypair,
        target_coordinator,
        transaction_domain,
    )
    .map_err(anyhow::Error::msg)
    .context("sign community HTTP mutation")?;
    client
        .post(format!("{rpc_base}{path}"))
        .json(&signed)
        .timeout(timeout)
        .send()
        .await
        .with_context(|| format!("POST authenticated community mutation to {rpc_base}{path}"))
}

enum ClaimPoll {
    Work(String, serde_json::Value),
    Idle,
    NotRegistered(String),
    Unreachable,
}

async fn decline_community_assignment(
    client: reqwest::Client,
    coordinator: String,
    job: serde_json::Value,
    worker_id: String,
    keypair: arc_crypto::KeyPair,
    reason: &'static str,
) {
    let Some(job_id) = job
        .get("job_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
    else {
        tracing::warn!(seed = %coordinator, "cannot decline community assignment without a job_id");
        return;
    };
    let decline = rpc::WorkResult {
        output_tokens: None,
        job_id: job_id.clone(),
        worker_id,
        success: false,
        declined: true,
        output: String::new(),
        output_hash: String::new(),
        tokens_generated: 0,
        total_ms: 0,
        ms_per_token: 0,
        engine: String::new(),
        error: Some(reason.to_string()),
        signed_attestation_hex: None,
    };
    match post_signed_community(
        &client,
        &coordinator,
        rpc::COMMUNITY_SUBMIT_WORK_PATH,
        decline,
        &keypair,
        std::time::Duration::from_secs(10),
    )
    .await
    {
        Ok(response) if response.status().is_success() => {
            tracing::debug!(job_id, seed = %coordinator, %reason, "declined community assignment");
        }
        Ok(response) => {
            tracing::warn!(
                job_id,
                seed = %coordinator,
                status = %response.status(),
                %reason,
                "coordinator rejected community assignment decline"
            );
        }
        Err(error) => {
            tracing::warn!(
                job_id,
                seed = %coordinator,
                %error,
                %reason,
                "could not decline community assignment"
            );
        }
    }
}

const COMMUNITY_PRESENCE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(15);
const COMMUNITY_SUBMIT_LATE_GRACE_SECS: u64 = 5 * 60;
const COMMUNITY_ASSIGNMENT_CLOCK_SKEW_SECS: u64 = 60;
const COMMUNITY_SUBMIT_BACKOFF_BASE_MS: u64 = 250;
const COMMUNITY_SUBMIT_BACKOFF_CAP_MS: u64 = 30_000;
const MANAGED_NODE_STOP_BUDGET_SECS: u64 = 4_420;
const _: () = assert!(
    rpc::PUBLIC_INFERENCE_REQUEST_TIMEOUT_SECS + COMMUNITY_SUBMIT_LATE_GRACE_SECS + 120
        == MANAGED_NODE_STOP_BUDGET_SECS
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommunitySubmitResponseDisposition {
    Accepted,
    Retry,
    Rejected,
}

#[derive(Debug)]
enum CommunitySubmitOutcome {
    Accepted { body: String },
    Rejected { body: String },
    DeadlineExceeded,
    LocalError,
}

impl CommunitySubmitOutcome {
    fn response_body(&self) -> Option<&str> {
        match self {
            Self::Accepted { body } | Self::Rejected { body } => Some(body),
            Self::DeadlineExceeded | Self::LocalError => None,
        }
    }
}

fn community_submit_response_disposition(
    status: reqwest::StatusCode,
    body: &str,
) -> CommunitySubmitResponseDisposition {
    if status.is_success() {
        return CommunitySubmitResponseDisposition::Accepted;
    }
    if matches!(
        status,
        reqwest::StatusCode::REQUEST_TIMEOUT
            | reqwest::StatusCode::TOO_MANY_REQUESTS
            | reqwest::StatusCode::BAD_GATEWAY
            | reqwest::StatusCode::SERVICE_UNAVAILABLE
            | reqwest::StatusCode::GATEWAY_TIMEOUT
    ) {
        return CommunitySubmitResponseDisposition::Retry;
    }
    if status == reqwest::StatusCode::CONFLICT {
        let body_lower = body.to_ascii_lowercase();
        let structured_in_progress = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|value| {
                value
                    .get("code")
                    .or_else(|| value.pointer("/error/code"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_ascii_lowercase)
            })
            .is_some_and(|code| {
                matches!(
                    code.as_str(),
                    "submit_in_progress" | "submission_in_progress" | "submitting"
                )
            });
        if structured_in_progress
            || body_lower.contains("already being verified")
            || body_lower.contains("submission is in progress")
            || body_lower.contains("submit is in progress")
        {
            return CommunitySubmitResponseDisposition::Retry;
        }
    }
    CommunitySubmitResponseDisposition::Rejected
}

fn community_submit_error_is_network(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .any(|error| {
            error.is_timeout()
                || error.is_connect()
                || error.is_request()
                || error.is_body()
                || error.status().is_some_and(|status| {
                    matches!(
                        status,
                        reqwest::StatusCode::REQUEST_TIMEOUT
                            | reqwest::StatusCode::TOO_MANY_REQUESTS
                            | reqwest::StatusCode::BAD_GATEWAY
                            | reqwest::StatusCode::SERVICE_UNAVAILABLE
                            | reqwest::StatusCode::GATEWAY_TIMEOUT
                    )
                })
        })
}

fn community_submit_deadline_unix_ms(submitted_at_unix_ms: i64) -> Option<i64> {
    let budget_ms = rpc::PUBLIC_INFERENCE_REQUEST_TIMEOUT_SECS
        .checked_add(COMMUNITY_SUBMIT_LATE_GRACE_SECS)?
        .checked_mul(1_000)?;
    submitted_at_unix_ms.checked_add(i64::try_from(budget_ms).ok()?)
}

fn community_submit_window(
    submitted_at_unix_ms: i64,
    expires_at_unix_ms: u64,
    now_unix_ms: i64,
) -> Result<std::time::Duration, String> {
    if submitted_at_unix_ms <= 0 {
        return Err("assignment omitted a positive submitted_at_unix_ms".to_string());
    }
    let expires_at_unix_ms = i64::try_from(expires_at_unix_ms)
        .map_err(|_| "assignment expiry exceeds the Unix timestamp range".to_string())?;
    if expires_at_unix_ms <= submitted_at_unix_ms {
        return Err("assignment expiry is not after its submission time".to_string());
    }
    let allowed_future_ms = i64::try_from(COMMUNITY_ASSIGNMENT_CLOCK_SKEW_SECS * 1_000)
        .expect("clock-skew constant fits i64");
    if submitted_at_unix_ms > now_unix_ms.saturating_add(allowed_future_ms) {
        return Err("assignment submission time is too far in the future".to_string());
    }
    let outer_deadline = community_submit_deadline_unix_ms(submitted_at_unix_ms)
        .ok_or_else(|| "assignment submission deadline overflowed".to_string())?;
    let deadline_unix_ms = expires_at_unix_ms.min(outer_deadline);
    let remaining_ms = deadline_unix_ms
        .checked_sub(now_unix_ms)
        .filter(|remaining| *remaining > 0)
        .ok_or_else(|| "assignment submission window has expired".to_string())?;
    Ok(std::time::Duration::from_millis(
        u64::try_from(remaining_ms).expect("positive i64 milliseconds fit u64"),
    ))
}

fn community_generation_required_positions(prompt_tokens: usize, max_tokens: u32) -> Option<usize> {
    let max_tokens = usize::try_from(max_tokens).ok()?;
    1usize.checked_add(prompt_tokens)?.checked_add(max_tokens)
}

fn community_generation_fits_context(
    prompt_tokens: usize,
    max_tokens: u32,
    max_seq: usize,
) -> bool {
    community_generation_required_positions(prompt_tokens, max_tokens)
        .is_some_and(|required| required <= max_seq)
}

fn community_submit_backoff(attempt: u32, jitter: u64) -> std::time::Duration {
    let exponent = attempt.min(16);
    let ceiling_ms = COMMUNITY_SUBMIT_BACKOFF_BASE_MS
        .saturating_mul(1u64 << exponent)
        .min(COMMUNITY_SUBMIT_BACKOFF_CAP_MS);
    let floor_ms = ceiling_ms / 2;
    let jitter_span = ceiling_ms.saturating_sub(floor_ms).saturating_add(1);
    std::time::Duration::from_millis(floor_ms + jitter % jitter_span)
}

fn community_log_body(body: &str) -> String {
    const MAX_CHARS: usize = 1_024;
    let mut chars = body.chars();
    let prefix: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{prefix}…[truncated]")
    } else {
        prefix
    }
}

async fn submit_community_result_with_retry(
    client: &reqwest::Client,
    coordinator: &str,
    result: &rpc::WorkResult,
    keypair: &arc_crypto::KeyPair,
    deadline: tokio::time::Instant,
) -> CommunitySubmitOutcome {
    let mut attempt = 0u32;
    loop {
        let now = tokio::time::Instant::now();
        let Some(remaining) = deadline.checked_duration_since(now) else {
            tracing::warn!(
                job_id = %result.job_id,
                seed = %coordinator,
                attempts = attempt,
                terminal = "deadline_exceeded",
                "community result submission reached its immutable assignment deadline"
            );
            return CommunitySubmitOutcome::DeadlineExceeded;
        };
        if remaining.is_zero() {
            tracing::warn!(
                job_id = %result.job_id,
                seed = %coordinator,
                attempts = attempt,
                terminal = "deadline_exceeded",
                "community result submission reached its immutable assignment deadline"
            );
            return CommunitySubmitOutcome::DeadlineExceeded;
        }

        attempt = attempt.saturating_add(1);
        let request_timeout = remaining.min(std::time::Duration::from_secs(
            rpc::COMMUNITY_SUBMIT_REQUEST_TIMEOUT_SECS,
        ));
        let attempt_future = async {
            let response = post_signed_community(
                client,
                coordinator,
                rpc::COMMUNITY_SUBMIT_WORK_PATH,
                (*result).clone(),
                keypair,
                request_timeout,
            )
            .await?;
            let status = response.status();
            let body = response
                .text()
                .await
                .context("read community submit response body")?;
            Ok::<_, anyhow::Error>((status, body))
        };

        let retry_reason = match tokio::time::timeout(remaining, attempt_future).await {
            Err(_) => "attempt_timeout".to_string(),
            Ok(Err(error)) if community_submit_error_is_network(&error) => {
                format!("network_error: {error:#}")
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    job_id = %result.job_id,
                    seed = %coordinator,
                    attempts = attempt,
                    terminal = "local_error",
                    %error,
                    "community result submission stopped on a non-network local error"
                );
                return CommunitySubmitOutcome::LocalError;
            }
            Ok(Ok((status, body))) => match community_submit_response_disposition(status, &body) {
                CommunitySubmitResponseDisposition::Accepted => {
                    tracing::info!(
                        job_id = %result.job_id,
                        seed = %coordinator,
                        attempts = attempt,
                        status = %status,
                        terminal = "accepted",
                        "community result submission completed"
                    );
                    return CommunitySubmitOutcome::Accepted { body };
                }
                CommunitySubmitResponseDisposition::Rejected => {
                    tracing::warn!(
                        job_id = %result.job_id,
                        seed = %coordinator,
                        attempts = attempt,
                        status = %status,
                        response = %community_log_body(&body),
                        terminal = "rejected",
                        "community result submission was terminally rejected"
                    );
                    return CommunitySubmitOutcome::Rejected { body };
                }
                CommunitySubmitResponseDisposition::Retry => {
                    format!("retryable_http_{status}")
                }
            },
        };

        let now = tokio::time::Instant::now();
        let Some(remaining) = deadline.checked_duration_since(now) else {
            continue;
        };
        let jitter_uuid = uuid::Uuid::new_v4().as_u128();
        let jitter = (jitter_uuid as u64) ^ (jitter_uuid >> 64) as u64;
        let delay = community_submit_backoff(attempt.saturating_sub(1), jitter).min(remaining);
        tracing::warn!(
            job_id = %result.job_id,
            seed = %coordinator,
            attempts = attempt,
            reason = %retry_reason,
            retry_in_ms = delay.as_millis(),
            "retrying immutable community result with a fresh authenticated envelope"
        );
        tokio::time::sleep(delay).await;
    }
}

fn is_genesis_migration_observer(
    genesis: Option<&config::GenesisConfig>,
    stake: u64,
    insecure_dev_mode: bool,
) -> bool {
    stake == 0
        && !insecure_dev_mode
        && genesis.is_some_and(|config| !config.chain.validator_set_complete)
}

fn chain_participation_allowed(
    stake: u64,
    migration_observer: bool,
    insecure_dev_validator_seed: bool,
) -> bool {
    !migration_observer && (stake > 0 || insecure_dev_validator_seed)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NodeRuntimeRoles {
    chain_participation: bool,
    tier1_background_inference: bool,
}

fn node_runtime_roles(chain_participation_enabled: bool, protocol_major: u16) -> NodeRuntimeRoles {
    NodeRuntimeRoles {
        chain_participation: chain_participation_enabled,
        tier1_background_inference: chain_participation_enabled && protocol_major < 3,
    }
}

fn validate_model_discovery_policy(cli: &Cli) -> Result<()> {
    if !cli.no_model_autodiscovery {
        return Ok(());
    }
    ensure!(
        !cli.community,
        "--no-model-autodiscovery is incompatible with --community; remove --no-model-autodiscovery to auto-discover or download a model, or remove --community for observer mode"
    );
    ensure!(
        cli.model.is_none(),
        "--no-model-autodiscovery is incompatible with --model; remove --no-model-autodiscovery to load the configured model, or omit --model for observer mode"
    );
    ensure!(
        !cli.full_integer_worker,
        "--no-model-autodiscovery is incompatible with --full-integer-worker; remove --no-model-autodiscovery and pass --model <exact GGUF path> to run a whole-model worker"
    );
    ensure!(
        !cli.community_shard_worker,
        "--no-model-autodiscovery is incompatible with --community-shard-worker; remove --no-model-autodiscovery and pass --model <exact GGUF path> to run a partial-shard worker"
    );
    ensure!(
        !cli.community_shard_coordinator,
        "--no-model-autodiscovery is incompatible with --community-shard-coordinator; shard coordinators require an explicit canonical --model"
    );
    ensure!(
        !cli.tokenizer_only,
        "--no-model-autodiscovery is incompatible with --tokenizer-only; remove --no-model-autodiscovery when loading a tokenizer"
    );
    ensure!(
        cli.shard_ranges.is_empty()
            && cli.shard_start.is_none()
            && cli.shard_end.is_none()
            && !cli.auto_shard_join,
        "--no-model-autodiscovery is incompatible with validator shard-holder flags (--shard-range, --shard-start, --shard-end, --auto-shard-join)"
    );
    ensure!(
        !cli.native_inference_runtime,
        "--no-model-autodiscovery is incompatible with --native-inference-runtime; remove --no-model-autodiscovery to run the native inference worker"
    );
    ensure!(
        cli.native_inference_artifact.is_none(),
        "--no-model-autodiscovery is incompatible with --native-inference-artifact; remove --no-model-autodiscovery to load a native model artifact, or omit --native-inference-artifact for observer mode"
    );
    Ok(())
}

fn should_auto_discover_model(cli: &Cli) -> Result<bool> {
    validate_model_discovery_policy(cli)?;
    Ok(!cli.no_model_autodiscovery
        && !cli.community_shard_worker
        && (cli.community || cli.community_mode || cli.stake == 0)
        && cli.model.is_none())
}

fn resolve_community_networking(
    cli: &Cli,
    stake: u64,
    community_rpc_bases: &[String],
) -> (bool, bool) {
    let community_mode =
        (cli.community_mode || stake == 0) && !cli.no_community && !cli.community_shard_worker;
    let community_networking = community_mode && !community_rpc_bases.is_empty();
    (community_mode, community_networking)
}

fn validate_full_integer_worker_role(
    cli: &Cli,
    stake: u64,
    community_rpc_bases: &[String],
) -> Result<()> {
    if !cli.full_integer_worker {
        return Ok(());
    }
    ensure!(
        !cli.no_model_autodiscovery,
        "--full-integer-worker is incompatible with --no-model-autodiscovery; remove --no-model-autodiscovery and pass --model <exact GGUF path>"
    );
    ensure!(
        !cli.community_shard_worker,
        "--full-integer-worker is incompatible with --community-shard-worker; whole-model and partial-shard worker roles cannot be combined"
    );
    ensure!(
        stake == 0,
        "--full-integer-worker is a stake-zero community role"
    );
    ensure!(
        !cli.no_community && !community_rpc_bases.is_empty(),
        "--full-integer-worker requires community networking and at least one explicit --community-rpc-url"
    );
    ensure!(
        cli.model.is_some(),
        "--full-integer-worker requires --model <exact GGUF path>"
    );
    ensure!(
        !cli.tokenizer_only,
        "--full-integer-worker is incompatible with --tokenizer-only"
    );
    ensure!(
        !cli.enable_i16,
        "--full-integer-worker is pinned to the canonical per-row INT8 reward profile and is incompatible with --enable-i16"
    );
    ensure!(
        cli.shard_ranges.is_empty()
            && cli.shard_start.is_none()
            && cli.shard_end.is_none()
            && !cli.auto_shard_join,
        "--full-integer-worker must not carry shard ranges or --auto-shard-join; it never advertises validator shards"
    );
    Ok(())
}

fn resolve_community_worker_model(
    inference_model: Option<&arc_inference::cached_integer_model::CachedIntegerModel>,
    model_artifact_id: Option<Hash256>,
) -> Option<(String, String, Hash256)> {
    inference_model.and_then(|model| {
        if !model.has_all_transformer_layers() || !model.has_canonical_i8_profile() {
            return None;
        }
        let artifact_id = model_artifact_id?;
        let model_name = format!(
            "arc-{}L-{}d-{}h-{}v",
            model.config.n_layers,
            model.config.d_model,
            model.config.n_heads,
            model.config.vocab_size
        );
        let model_id = format!("0x{}", hex::encode(artifact_id.0));
        Some((model_name, model_id, artifact_id))
    })
}

fn whole_model_community_worker_active(
    community_networking: bool,
    has_canonical_full_worker_model: bool,
) -> bool {
    community_networking && has_canonical_full_worker_model
}

fn open_whole_worker_attestation_nonce_store(
    data_dir: &Path,
    worker_address: Hash256,
    enabled: bool,
) -> Result<Option<arc_node::worker_attestation_nonce::WorkerAttestationNonceStore>> {
    if !enabled {
        return Ok(None);
    }
    let store = arc_node::worker_attestation_nonce::WorkerAttestationNonceStore::open(
        data_dir,
        worker_address,
    )
    .with_context(|| {
        format!(
            "failed to open durable community worker attestation nonce store under {}",
            data_dir.display()
        )
    })?;
    tracing::info!(
        worker = %format!("0x{}", worker_address.to_hex()),
        next_nonce = store.next_nonce(),
        path = %store.state_path().display(),
        "Durable community worker attestation nonce store ready"
    );
    Ok(Some(store))
}

struct WholeWorkerFailureControl {
    status: Arc<arc_node::community_worker::CommunityWorkerStatus>,
    whole_worker_stop_tx: tokio::sync::watch::Sender<bool>,
    chain_participation: bool,
    background_admission_shutdown_tx: tokio::sync::watch::Sender<bool>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    fatal_error: Arc<std::sync::Mutex<Option<String>>>,
}

impl WholeWorkerFailureControl {
    fn halt_on_attestation_failure(&self, reason: String) {
        self.status
            .record_outcome(arc_node::community_worker::JobOutcome::Failed);
        self.status.record_registration_round(0);
        self.status
            .set_state(arc_node::community_worker::WorkerState::Reconnecting);
        let _ = self.whole_worker_stop_tx.send(true);
        if !self.chain_participation {
            let mut slot = self
                .fatal_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.is_none() {
                *slot = Some(reason);
            }
            drop(slot);
            let _ = self.background_admission_shutdown_tx.send(true);
            let _ = self.shutdown_tx.send(true);
        }
    }
}

fn resolve_integrated_shard_threads(
    explicit_threads_source: Option<clap::parser::ValueSource>,
    cli_threads: usize,
) -> usize {
    match explicit_threads_source {
        Some(clap::parser::ValueSource::CommandLine)
        | Some(clap::parser::ValueSource::EnvVariable) => cli_threads,
        _ => community_shard_cli::DEFAULT_WORKER_THREADS,
    }
}

fn validate_community_shard_worker_role(
    cli: &Cli,
    stake: u64,
    community_rpc_bases: &[String],
    allow_insecure_community_rpc: bool,
    threads: usize,
    available_parallelism: usize,
) -> Result<
    Option<(
        community_shard_cli::ShardWorkerLaunchSpec,
        community_shard_cli::ValidatedInputs,
    )>,
> {
    if !cli.community_shard_worker {
        ensure!(
            cli.community_shard_coordinator_url.is_none()
                && cli.community_shard_coordinator_id.is_none()
                && cli.community_shard_transaction_domain.is_none()
                && cli.community_shard_expected_model_id.is_none()
                && cli.community_shard_max_working_set_bytes.is_none()
                && cli.community_shard_max_kv_cache_bytes.is_none()
                && cli.community_shard_max_resident_layers.is_none()
                && !cli.community_shard_allow_insecure_for_loopback,
            "--community-shard-* worker pin and budget flags require --community-shard-worker"
        );
        return Ok(None);
    }
    ensure!(
        stake == 0,
        "--community-shard-worker is a stake-zero community role"
    );
    ensure!(
        !cli.no_community,
        "--community-shard-worker is incompatible with --no-community"
    );
    ensure!(
        !cli.no_model_autodiscovery,
        "--community-shard-worker is incompatible with --no-model-autodiscovery"
    );
    ensure!(
        !cli.full_integer_worker,
        "--community-shard-worker is incompatible with --full-integer-worker; whole-model and partial-shard worker roles cannot be combined"
    );
    ensure!(
        !cli.community && !cli.community_mode,
        "--community-shard-worker is incompatible with --community and --community-mode; it never downloads models or registers whole-model capabilities"
    );
    ensure!(
        community_rpc_bases.is_empty(),
        "--community-shard-worker forbids --community-rpc-url and ARC_COMMUNITY_RPC_URLS; configure only the single pinned --community-shard-coordinator-url"
    );
    ensure!(
        !allow_insecure_community_rpc,
        "--community-shard-worker forbids --allow-insecure-community-rpc; use HTTPS or --community-shard-allow-insecure-for-loopback for literal loopback testing"
    );
    ensure!(
        !cli.community_shard_coordinator,
        "--community-shard-worker is incompatible with --community-shard-coordinator"
    );
    ensure!(
        !cli.enable_community_rewards_v1,
        "--community-shard-worker is incompatible with --enable-community-rewards-v1; multi-worker shard results are not reward-eligible"
    );
    ensure!(
        !cli.community_release_on_verification
            && !cli.community_twin_execution
            && !cli.community_demand_pump
            && !cli.community_demand_dry_run
            && !cli.community_region_probe,
        "--community-shard-worker is incompatible with coordinator and whole-worker community flags"
    );
    ensure!(
        !cli.tokenizer_only,
        "--community-shard-worker is incompatible with --tokenizer-only"
    );
    ensure!(
        !cli.enable_i16,
        "--community-shard-worker is pinned to the canonical per-row INT8 profile and is incompatible with --enable-i16"
    );
    ensure!(
        cli.shard_ranges.is_empty()
            && cli.shard_start.is_none()
            && cli.shard_end.is_none()
            && !cli.auto_shard_join
            && cli.shard_hosts.is_empty(),
        "--community-shard-worker must not carry validator shard ranges, --shard-hosts, or --auto-shard-join"
    );
    ensure!(
        !cli.proposer_mode
            && cli.native_inference_activation.is_none()
            && !cli.native_inference_runtime,
        "--community-shard-worker is incompatible with proposer and native validator inference roles"
    );
    let model_path = cli.model.as_deref().ok_or_else(|| {
        anyhow::anyhow!("--community-shard-worker requires --model <exact GGUF path>")
    })?;
    ensure!(
        !model_path.ends_with(".arc-int8"),
        "--community-shard-worker requires a canonical GGUF --model artifact, not .arc-int8"
    );
    let coordinator_url = cli
        .community_shard_coordinator_url
        .as_ref()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "--community-shard-worker requires pinned --community-shard-coordinator-url"
            )
        })?
        .clone();
    let coordinator_id = cli.community_shard_coordinator_id.ok_or_else(|| {
        anyhow::anyhow!("--community-shard-worker requires pinned --community-shard-coordinator-id")
    })?;
    let transaction_domain = cli.community_shard_transaction_domain.ok_or_else(|| {
        anyhow::anyhow!(
            "--community-shard-worker requires pinned --community-shard-transaction-domain"
        )
    })?;
    let expected_model_id = cli.community_shard_expected_model_id.ok_or_else(|| {
        anyhow::anyhow!(
            "--community-shard-worker requires pinned --community-shard-expected-model-id"
        )
    })?;
    let max_working_set_bytes = cli.community_shard_max_working_set_bytes.ok_or_else(|| {
        anyhow::anyhow!(
            "--community-shard-worker requires explicit --community-shard-max-working-set-bytes"
        )
    })?;
    let max_kv_cache_bytes = cli
        .community_shard_max_kv_cache_bytes
        .unwrap_or(arc_node::community_shard_executor::DEFAULT_MAX_KV_CACHE_BYTES);
    let spec = community_shard_cli::ShardWorkerLaunchSpec {
        coordinator_url,
        coordinator_id,
        transaction_domain,
        expected_model_id,
        model_path: PathBuf::from(model_path),
        worker_name: "arc-integrated-shard-worker".to_string(),
        max_working_set_bytes,
        max_kv_cache_bytes,
        max_resident_layers: cli.community_shard_max_resident_layers,
        threads,
        allow_insecure_for_loopback: cli.community_shard_allow_insecure_for_loopback,
        report_mode: "integrated",
        prevent_sleep_during_jobs: cli.prevent_sleep_during_jobs,
    };
    let validated =
        community_shard_cli::validate_launch_spec_with_parallelism(&spec, available_parallelism)?;
    Ok(Some((spec, validated)))
}

fn validate_pinned_shard_transaction_domain(
    pinned_transaction_domain: Hash256,
    active_local_recovery_domain: Option<Hash256>,
) -> Result<()> {
    ensure!(
        pinned_transaction_domain != Hash256::ZERO,
        "--community-shard-transaction-domain must be nonzero"
    );
    if let Some(local_domain) = active_local_recovery_domain {
        ensure!(
            local_domain == pinned_transaction_domain,
            "--community-shard-transaction-domain {} does not match this node's active local recovery transaction domain {}",
            pinned_transaction_domain.to_hex(),
            local_domain.to_hex()
        );
    }
    Ok(())
}

fn validate_community_rewards_v1_state(
    community_rewards_v1_enabled: bool,
    activation_height: Option<u64>,
) -> Result<()> {
    ensure!(
        !community_rewards_v1_enabled || activation_height.is_some(),
        "--enable-community-rewards-v1 requires [chain].community_rewards_v1_activation_height in canonical genesis"
    );
    Ok(())
}

fn validate_legacy_v3_wire_state(
    protocol_major: u16,
    has_native_context: bool,
    has_native_migration: bool,
) -> Result<()> {
    ensure!(
        protocol_major == 3 && !has_native_context && !has_native_migration,
        "--legacy-v3-wire requires existing protocol-3 state without native activation or migration; remove compatibility mode across the upgraded fleet before native activation"
    );
    Ok(())
}

#[cfg(feature = "benchmark-tools")]
fn benchmark_mode_enabled(cli: &Cli) -> bool {
    cli.benchmark
}

#[cfg(not(feature = "benchmark-tools"))]
fn benchmark_mode_enabled(_cli: &Cli) -> bool {
    false
}

#[cfg(feature = "benchmark-tools")]
fn validate_benchmark_runtime(
    cli: &Cli,
    rpc_addr: &str,
    peers: &[String],
    community_rpc_urls: &[String],
    stake: u64,
) -> Result<()> {
    if !cli.benchmark {
        return Ok(());
    }

    let rpc_socket = rpc_addr.parse::<SocketAddr>().with_context(|| {
        format!("benchmark RPC listen must be a numeric socket address, got {rpc_addr:?}")
    })?;
    ensure!(
        rpc_socket.ip().is_loopback(),
        "benchmark RPC must listen on a numeric loopback address"
    );
    for peer in peers {
        let peer_socket = peer.parse::<SocketAddr>().with_context(|| {
            format!("benchmark P2P peer must be a numeric socket address, got {peer:?}")
        })?;
        ensure!(
            peer_socket.ip().is_loopback(),
            "benchmark P2P peers must use numeric loopback addresses"
        );
    }

    ensure!(
        cli.insecure_dev_validator_seed && cli.genesis.is_none() && stake > 0,
        "--benchmark requires an isolated local devnet: a positive stake, --insecure-dev-validator-seed, and no --genesis"
    );
    ensure!(
        community_rpc_urls.is_empty()
            && cli.shard_hosts.is_empty()
            && !cli.auto_shard_join
            && !cli.enable_community_rewards_v1
            && !cli.community
            && !cli.community_mode
            && !cli.community_shard_worker,
        "--benchmark forbids community, shard, reward, and auto-join network targets"
    );

    Ok(())
}

fn identity_requires_persistent_role(cli: &Cli, community_rpc_urls: &[String]) -> bool {
    cli.community
        || cli.community_mode
        || cli.full_integer_worker
        || cli.community_shard_worker
        || cli.enable_community_rewards_v1
        || !community_rpc_urls.is_empty()
        || !cli.shard_hosts.is_empty()
        || cli.auto_shard_join
        || !cli.shard_ranges.is_empty()
        || cli.shard_start.is_some()
        || cli.shard_end.is_some()
}

fn validate_identity_runtime(
    cli: &Cli,
    rpc_addr: &str,
    peers: &[String],
    community_rpc_urls: &[String],
    keyfile_configured: bool,
    seed_configured: bool,
    stake: u64,
) -> Result<bool> {
    let rpc_socket = rpc_addr.parse::<SocketAddr>();
    let peer_sockets = peers
        .iter()
        .map(|peer| {
            peer.parse::<SocketAddr>().with_context(|| {
                format!("identity P2P peer must be a numeric socket address, got {peer:?}")
            })
        })
        .collect::<Result<Vec<_>>>();
    let persistent_role = identity_requires_persistent_role(cli, community_rpc_urls);

    if seed_configured {
        ensure!(
            cli.insecure_dev_validator_seed,
            "every validator seed requires --insecure-dev-validator-seed; use a generated mode-0600 --validator-key-file for persistent or networked identity"
        );
        let rpc_socket = rpc_socket.with_context(|| {
            format!(
                "insecure development seed RPC must be a numeric socket address, got {rpc_addr:?}"
            )
        })?;
        ensure!(
            rpc_socket.ip().is_loopback(),
            "insecure development seed RPC must use a numeric loopback address"
        );
        for peer in peer_sockets? {
            ensure!(
                peer.ip().is_loopback(),
                "insecure development seed P2P peers must use numeric loopback addresses"
            );
        }
        ensure!(
            !persistent_role,
            "insecure development seeds cannot be used for community, reward, shard, auto-join, or external RPC roles; generate a persistent keyfile"
        );
        return Ok(false);
    }

    ensure!(
        !cli.insecure_dev_validator_seed,
        "--insecure-dev-validator-seed requires an explicit --validator-seed or [validator].seed"
    );
    if keyfile_configured || stake > 0 {
        return Ok(false);
    }

    let strictly_loopback = rpc_socket.is_ok_and(|socket| socket.ip().is_loopback())
        && peer_sockets.is_ok_and(|sockets| sockets.iter().all(|socket| socket.ip().is_loopback()));
    ensure!(
        strictly_loopback && !persistent_role,
        "a persistent node identity is required for non-loopback networking and every community/reward/shard role: create an arc-keygen-compatible mode-0600 keyfile, pass --validator-key-file <path>, and preserve it across restarts; ephemeral observer identity is local-only and changes on restart"
    );
    Ok(true)
}

async fn auto_shard_join(
    cli: &Cli,
    rpc_base: &str,
    advertised_socket: &str,
    model_artifact_id: Hash256,
    shape: &arc_inference::gguf_meta::ModelShape,
    execution_profile: &str,
) -> Option<(usize, usize)> {
    if rpc_base.is_empty() {
        tracing::warn!(
            "auto-shard requires an explicit --community-rpc-url; P2P peers are not RPC origins"
        );
        return None;
    }
    let url = format!("{rpc_base}/shards/join");
    let model_id_hex = hex::encode(model_artifact_id.0);

    let body = serde_json::json!({
        "socket_addr": advertised_socket,
        "node_name": public_node_name(cli),
        "model_id": model_id_hex,
        "model_name": shape.name.clone().unwrap_or_else(|| shape.architecture.clone()),
        "execution_profile": execution_profile,
        "total_layers": shape.block_count,
        "available_memory_mb": detect_ram_mb(),
        "gpu_tier": 0u8,
    });

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;
    let resp = match client.post(&url).json(&body).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("auto-shard: POST {} failed: {}", url, e);
            return None;
        }
    };
    if !resp.status().is_success() {
        tracing::warn!("auto-shard: {} returned HTTP {}", url, resp.status());
        return None;
    }
    let v: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("auto-shard: response parse failed: {}", e);
            return None;
        }
    };
    let start = v.get("assigned_start_layer")?.as_u64()? as usize;
    let end = v.get("assigned_end_layer")?.as_u64()? as usize;
    Some((start, end))
}

fn advertised_shard_rpc_origin(cli: &Cli, rpc_addr: &str) -> Result<String> {
    let raw = match std::env::var("ARC_PUBLIC_SOCKET") {
        Ok(value) if !value.trim().is_empty() => value,
        Ok(_) => anyhow::bail!("ARC_PUBLIC_SOCKET must not be empty"),
        Err(std::env::VarError::NotPresent) if cli.rpc_unix.is_some() => anyhow::bail!(
            "a --rpc-unix shard holder requires ARC_PUBLIC_SOCKET to name its reviewed public gateway"
        ),
        Err(std::env::VarError::NotPresent) => rpc_addr.to_string(),
        Err(error) => return Err(anyhow::anyhow!("cannot read ARC_PUBLIC_SOCKET: {error}")),
    };
    let canonical = rpc::canonical_shard_rpc_origin(&raw)
        .map_err(|error| anyhow::anyhow!("invalid advertised shard RPC origin: {error}"))?;
    if cli.rpc_unix.is_some() {
        rpc::validate_community_rpc_bases(std::slice::from_ref(&canonical), false)
            .map_err(|error| anyhow::anyhow!("unsafe production shard RPC origin: {error}"))?;
    }
    Ok(canonical)
}

fn shutdown_exit_code(wal_result: &Result<(), arc_state::StateError>) -> i32 {
    if wal_result.is_ok() { 0 } else { 1 }
}

fn exit_after_clean_shutdown() -> ! {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(0);
}

const DESKTOP_SHUTDOWN_CONTROL_DIR_NAME: &str = ".arc-desktop-control";
const DESKTOP_SHUTDOWN_TOKEN_FILE_NAME: &str = "token";
const DESKTOP_SHUTDOWN_REQUEST_FILE_NAME: &str = "request";
const DESKTOP_SHUTDOWN_REQUEST_SCHEMA: &str = "arc.desktop.shutdown.v1";
const DESKTOP_SHUTDOWN_FILE_MAX_BYTES: u64 = 256;

#[derive(Clone)]
struct DesktopShutdownControl {
    request_file: PathBuf,
    expected_token: [u8; 32],
    armed_receipt_nonce: [u8; 32],
    data_dir: PathBuf,
    executable: PathBuf,
    genesis: PathBuf,
}

#[derive(Clone)]
struct DesktopShutdownReceiptIdentity {
    data_dir: PathBuf,
    expected_token: [u8; 32],
    nonce: [u8; 32],
    executable: PathBuf,
    genesis: PathBuf,
}

impl DesktopShutdownReceiptIdentity {
    fn acknowledge(&self) -> Result<()> {
        arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
            &self.data_dir,
            &self.expected_token,
            &self.nonce,
            &self.executable,
            &self.genesis,
        )
        .context("failed to durably acknowledge the desktop shutdown receipt")
    }
}

impl Drop for DesktopShutdownReceiptIdentity {
    fn drop(&mut self) {
        self.expected_token.zeroize();
        self.nonce.zeroize();
    }
}

impl Drop for DesktopShutdownControl {
    fn drop(&mut self) {
        self.expected_token.zeroize();
        self.armed_receipt_nonce.zeroize();
    }
}

fn prepare_desktop_shutdown_control(
    data_dir: &Path,
    token_file: Option<&Path>,
    genesis_file: Option<&Path>,
) -> Result<Option<DesktopShutdownControl>> {
    let Some(token_file) = token_file else {
        return Ok(None);
    };
    let canonical_data_dir = data_dir.canonicalize().with_context(|| {
        format!(
            "failed to canonicalize node data directory {} for desktop shutdown control",
            data_dir.display()
        )
    })?;
    let control_dir = canonical_data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    arc_crypto::secret_file::validate_private_directory(&control_dir).with_context(|| {
        format!(
            "desktop shutdown control directory is not private: {}",
            control_dir.display()
        )
    })?;
    let expected_token_file = control_dir.join(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
    let canonical_token_file = token_file.canonicalize().with_context(|| {
        format!(
            "failed to canonicalize desktop shutdown token {}",
            token_file.display()
        )
    })?;
    ensure!(
        canonical_token_file == expected_token_file,
        "desktop shutdown token must be the exact {} file inside --data-dir",
        DESKTOP_SHUTDOWN_TOKEN_FILE_NAME
    );
    let mut token_file_handle = arc_crypto::secret_file::open_private(&canonical_token_file)
        .with_context(|| {
            format!(
                "failed to open private desktop shutdown token {}",
                canonical_token_file.display()
            )
        })?;
    ensure!(
        token_file_handle.metadata()?.len() <= DESKTOP_SHUTDOWN_FILE_MAX_BYTES,
        "desktop shutdown token exceeds its bounded size"
    );
    let mut token_text = Zeroizing::new(String::new());
    std::io::Read::by_ref(&mut token_file_handle)
        .take(DESKTOP_SHUTDOWN_FILE_MAX_BYTES + 1)
        .read_to_string(&mut token_text)
        .context("failed to read bounded desktop shutdown token")?;
    ensure!(
        token_text.len() as u64 <= DESKTOP_SHUTDOWN_FILE_MAX_BYTES,
        "desktop shutdown token exceeds its bounded size"
    );
    let trimmed = token_text.trim();
    ensure!(
        trimmed.len() == 64,
        "desktop shutdown token must contain exactly 32 hexadecimal bytes"
    );
    let decoded =
        Zeroizing::new(hex::decode(trimmed).context("desktop shutdown token is not hexadecimal")?);
    ensure!(
        decoded.len() == 32,
        "desktop shutdown token must contain exactly 32 bytes"
    );
    let mut expected_token = [0u8; 32];
    expected_token.copy_from_slice(&decoded);
    let genesis = genesis_file
        .ok_or_else(|| anyhow::anyhow!("desktop-managed nodes require an explicit genesis file"))?
        .canonicalize()
        .context("failed to canonicalize desktop-managed genesis file")?;
    let executable = std::env::current_exe()
        .context("failed to resolve the running node executable for shutdown receipt binding")?
        .canonicalize()
        .context("failed to canonicalize the running node executable")?;
    let armed_receipt_nonce = arc_crypto::secret_file::load_desktop_shutdown_receipt_nonce(
        &canonical_data_dir,
        &expected_token,
        &executable,
        &genesis,
    )
    .context("failed to validate the supervisor's desktop shutdown receipt")?
    .ok_or_else(|| {
        anyhow::anyhow!("desktop-managed node startup requires a prearmed durable shutdown receipt")
    })?;
    Ok(Some(DesktopShutdownControl {
        request_file: control_dir.join(DESKTOP_SHUTDOWN_REQUEST_FILE_NAME),
        expected_token,
        armed_receipt_nonce,
        data_dir: canonical_data_dir,
        executable,
        genesis,
    }))
}

fn constant_time_token_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right.iter())
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

fn take_authenticated_desktop_shutdown_request(
    control: &DesktopShutdownControl,
) -> Result<Option<DesktopShutdownReceiptIdentity>> {
    let mut request_file = match arc_crypto::secret_file::open_private(&control.request_file) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to open private desktop shutdown request {}",
                    control.request_file.display()
                )
            });
        }
    };
    let parsed = (|| -> Result<Option<DesktopShutdownReceiptIdentity>> {
        ensure!(
            request_file.metadata()?.len() <= DESKTOP_SHUTDOWN_FILE_MAX_BYTES,
            "desktop shutdown request exceeds its bounded size"
        );
        let mut request_text = Zeroizing::new(String::new());
        std::io::Read::by_ref(&mut request_file)
            .take(DESKTOP_SHUTDOWN_FILE_MAX_BYTES + 1)
            .read_to_string(&mut request_text)
            .context("failed to read bounded desktop shutdown request")?;
        ensure!(
            request_text.len() as u64 <= DESKTOP_SHUTDOWN_FILE_MAX_BYTES,
            "desktop shutdown request exceeds its bounded size"
        );
        let mut lines = request_text.lines();
        ensure!(
            lines.next() == Some(DESKTOP_SHUTDOWN_REQUEST_SCHEMA),
            "desktop shutdown request has an invalid schema"
        );
        let target_pid = lines
            .next()
            .and_then(|line| line.strip_prefix("pid="))
            .ok_or_else(|| anyhow::anyhow!("desktop shutdown request omits its target PID"))?
            .parse::<u32>()
            .context("desktop shutdown request target PID is invalid")?;
        let token = lines
            .next()
            .and_then(|line| line.strip_prefix("token="))
            .ok_or_else(|| anyhow::anyhow!("desktop shutdown request omits its token"))?;
        let nonce = lines
            .next()
            .and_then(|line| line.strip_prefix("nonce="))
            .ok_or_else(|| anyhow::anyhow!("desktop shutdown request omits its receipt nonce"))?;
        ensure!(
            lines.next().is_none(),
            "desktop shutdown request contains trailing fields"
        );
        ensure!(
            token.len() == 64,
            "desktop shutdown request token has an invalid length"
        );
        let decoded = Zeroizing::new(
            hex::decode(token).context("desktop shutdown request token is not hex")?,
        );
        ensure!(
            decoded.len() == 32,
            "desktop shutdown request token has an invalid length"
        );
        let mut candidate = [0u8; 32];
        candidate.copy_from_slice(&decoded);
        let authenticated = constant_time_token_eq(&control.expected_token, &candidate);
        candidate.zeroize();
        ensure!(authenticated, "desktop shutdown request token is invalid");
        let nonce_decoded = Zeroizing::new(
            hex::decode(nonce).context("desktop shutdown request nonce is not hex")?,
        );
        ensure!(
            nonce_decoded.len() == 32,
            "desktop shutdown request nonce has an invalid length"
        );
        let mut receipt_nonce = [0u8; 32];
        receipt_nonce.copy_from_slice(&nonce_decoded);
        if target_pid != std::process::id() {
            receipt_nonce.zeroize();
            return Ok(None);
        }
        ensure!(
            constant_time_token_eq(&control.armed_receipt_nonce, &receipt_nonce),
            "desktop shutdown request has no armed durable receipt"
        );
        Ok(Some(DesktopShutdownReceiptIdentity {
            data_dir: control.data_dir.clone(),
            expected_token: control.expected_token,
            nonce: receipt_nonce,
            executable: control.executable.clone(),
            genesis: control.genesis.clone(),
        }))
    })();
    let removal =
        arc_crypto::secret_file::remove_private_while_open(&request_file, &control.request_file);
    drop(request_file);
    match removal {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to consume private desktop shutdown request {}",
                    control.request_file.display()
                )
            });
        }
    }
    parsed
}

async fn wait_for_authenticated_desktop_shutdown(
    control: DesktopShutdownControl,
    mut http_shutdown: tokio::sync::watch::Receiver<bool>,
) -> Option<DesktopShutdownReceiptIdentity> {
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(200));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *http_shutdown.borrow() {
            return None;
        }
        tokio::select! {
            biased;
            changed = http_shutdown.changed() => {
                if changed.is_err() || *http_shutdown.borrow_and_update() {
                    return None;
                }
            }
            _ = poll.tick() => {
                match take_authenticated_desktop_shutdown_request(&control) {
                    Ok(Some(receipt)) => return Some(receipt),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(%error, "ignored invalid desktop shutdown request");
                    }
                }
            }
        }
    }
}

async fn wait_for_desktop_worker_quiescence(
    control: DesktopShutdownControl,
    admission: Arc<arc_node::native_inference::NativeRequestAdmission>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    use arc_crypto::secret_file::{
        DesktopWorkerQuiescenceResponse, DesktopWorkerQuiescenceStatus,
        publish_desktop_worker_quiescence_response, take_desktop_worker_quiescence_request,
    };
    let mut poll = tokio::time::interval(std::time::Duration::from_millis(100));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *shutdown.borrow() {
            return;
        }
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow_and_update() { return; }
            }
            _ = poll.tick() => {
                let request = match take_desktop_worker_quiescence_request(
                    &control.data_dir,
                    std::process::id(),
                    &control.expected_token,
                    &control.armed_receipt_nonce,
                ) {
                    Ok(Some(request)) => request,
                    Ok(None) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "ignored invalid desktop worker-quiescence request");
                        continue;
                    }
                };
                let gate = admission.worker_execution_gate();
                let (status, active_jobs) = match request.action {
                    arc_crypto::secret_file::DesktopWorkerQuiescenceAction::Quiesce => {
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|duration| duration.as_millis() as u64)
                            .unwrap_or(u64::MAX);
                        let remaining = request.lease_deadline_unix_ms.saturating_sub(now_ms);
                        let lease_deadline = tokio::time::Instant::now()
                            + std::time::Duration::from_millis(remaining);
                        match gate.quiesce(
                            request.request_id,
                            std::time::Duration::from_millis(u64::from(request.timeout_ms)),
                            lease_deadline,
                        ).await {
                            arc_node::native_inference::WorkerQuiescenceResult::Quiesced { active_jobs } =>
                                (DesktopWorkerQuiescenceStatus::Quiesced, active_jobs),
                            arc_node::native_inference::WorkerQuiescenceResult::Busy { active_jobs } =>
                                (DesktopWorkerQuiescenceStatus::Busy, active_jobs),
                        }
                    }
                    arc_crypto::secret_file::DesktopWorkerQuiescenceAction::Resume => {
                        match gate.resume(request.request_id) {
                            Ok(active_jobs) => (DesktopWorkerQuiescenceStatus::Resumed, active_jobs),
                            Err(_) => (DesktopWorkerQuiescenceStatus::Error, gate.active_jobs()),
                        }
                    }
                };
                let response = DesktopWorkerQuiescenceResponse {
                    pid: std::process::id(),
                    receipt_nonce: control.armed_receipt_nonce,
                    request_id: request.request_id,
                    status,
                    active_jobs: u64::try_from(active_jobs).unwrap_or(u64::MAX),
                };
                if let Err(error) = publish_desktop_worker_quiescence_response(&control.data_dir, response) {
                    tracing::error!(%error, "failed to publish desktop worker-quiescence response");
                }
            }
        }
    }
}

fn broadcast_node_shutdown(
    shutdown_requested: &std::sync::atomic::AtomicBool,
    http_shutdown: &tokio::sync::watch::Sender<bool>,
    background_admission_shutdown: &tokio::sync::watch::Sender<bool>,
) {
    shutdown_requested.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = background_admission_shutdown.send(true);
    let _ = http_shutdown.send(true);
}

#[cfg(unix)]
const RUNTIME_HEARTBEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(unix)]
const SHUTDOWN_STALL_EXIT_AFTER: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(unix)]
const SHUTDOWN_STALL_EXIT_CODE: i32 = 1;

#[cfg(any(unix, test))]
struct ShutdownStallWatch {
    last_beat: u64,
    last_progress: Instant,
    limit: std::time::Duration,
}

#[cfg(any(unix, test))]
impl ShutdownStallWatch {
    fn new(beat: u64, now: Instant, limit: std::time::Duration) -> Self {
        Self {
            last_beat: beat,
            last_progress: now,
            limit,
        }
    }

    fn observe(&mut self, beat: u64, now: Instant) -> Option<std::time::Duration> {
        if beat != self.last_beat {
            self.last_beat = beat;
            self.last_progress = now;
            return None;
        }
        let stalled = now.saturating_duration_since(self.last_progress);
        (stalled >= self.limit).then_some(stalled)
    }
}

#[cfg(unix)]
fn spawn_runtime_heartbeat() -> Arc<std::sync::atomic::AtomicU64> {
    let beat = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let counter = beat.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(RUNTIME_HEARTBEAT_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    beat
}

#[cfg(unix)]
fn spawn_sigterm_thread(
    runtime_heartbeat: Arc<std::sync::atomic::AtomicU64>,
    on_sigterm: impl FnOnce() + Send + 'static,
) -> Result<()> {
    let (armed_tx, armed_rx) = std::sync::mpsc::sync_channel::<std::io::Result<()>>(1);
    std::thread::Builder::new()
        .name("arc-sigterm".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_io()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = armed_tx.send(Err(error));
                    return;
                }
            };
            let received = runtime.block_on(async move {
                let mut sigterm =
                    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    {
                        Ok(sigterm) => sigterm,
                        Err(error) => {
                            let _ = armed_tx.send(Err(error));
                            return false;
                        }
                    };
                let _ = armed_tx.send(Ok(()));
                sigterm.recv().await.is_some()
            });
            if !received {
                return;
            }
            let started = std::thread::Builder::new()
                .name("arc-shutdown-deadline".to_string())
                .spawn(move || exit_when_shutdown_stalls(&runtime_heartbeat));
            if let Err(error) = started {
                tracing::warn!(%error, "could not start the shutdown deadline thread");
            }
            on_sigterm();
        })
        .context("failed to start the SIGTERM thread")?;
    armed_rx
        .recv()
        .context("the SIGTERM thread exited before arming")?
        .context("failed to arm the SIGTERM handler")?;
    Ok(())
}

#[cfg(unix)]
fn exit_when_shutdown_stalls(runtime_heartbeat: &std::sync::atomic::AtomicU64) {
    use std::sync::atomic::Ordering;
    let mut watch = ShutdownStallWatch::new(
        runtime_heartbeat.load(Ordering::Relaxed),
        Instant::now(),
        SHUTDOWN_STALL_EXIT_AFTER,
    );
    loop {
        std::thread::sleep(RUNTIME_HEARTBEAT_EVERY);
        if let Some(stalled) =
            watch.observe(runtime_heartbeat.load(Ordering::Relaxed), Instant::now())
        {
            tracing::error!(
                stalled_secs = stalled.as_secs(),
                exit_code = SHUTDOWN_STALL_EXIT_CODE,
                "Node runtime has run no task since SIGTERM; exiting without a clean shutdown"
            );
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            std::process::exit(SHUTDOWN_STALL_EXIT_CODE);
        }
    }
}

fn complete_startup_shutdown_if_requested(
    shutdown_requested: &std::sync::atomic::AtomicBool,
    state: Option<&StateDB>,
    desktop_shutdown_receipt: &std::sync::Mutex<Option<DesktopShutdownReceiptIdentity>>,
) -> Result<bool> {
    if !shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
        return Ok(false);
    }
    let authenticated_desktop_shutdown = desktop_shutdown_receipt
        .lock()
        .map_err(|_| anyhow::anyhow!("desktop shutdown receipt lock was poisoned"))?
        .is_some();
    if state.is_none() && authenticated_desktop_shutdown {
        return Ok(false);
    }
    if let Some(state) = state {
        state
            .try_sync_wal()
            .context("startup shutdown WAL durability barrier failed")?;
        if let Some(receipt) = desktop_shutdown_receipt
            .lock()
            .map_err(|_| anyhow::anyhow!("desktop shutdown receipt lock was poisoned"))?
            .take()
        {
            receipt.acknowledge()?;
        }
        tracing::info!(
            "shutdown requested during initialization; persistent state is durable and later runtime stages were skipped"
        );
    } else {
        tracing::info!(
            "shutdown requested before persistent state opened; later initialization stages were skipped"
        );
    }
    Ok(true)
}

fn early_worker_startup_role_for_cli(
    cli: &Cli,
    stake: u64,
    chain_participation_enabled: bool,
    rpc_listener: &rpc::RpcListen,
) -> Option<arc_node::worker_startup::EarlyWorkerStartupRole> {
    arc_node::worker_startup::early_worker_startup_role(
        &arc_node::worker_startup::WorkerStartupPolicyInput {
            full_integer_worker: cli.full_integer_worker,
            community_shard_worker: cli.community_shard_worker,
            stake,
            chain_participation_enabled,
            is_shard_holder: !cli.shard_ranges.is_empty()
                || cli.shard_start.is_some()
                || cli.shard_end.is_some(),
            auto_shard_join: cli.auto_shard_join,
            community_shard_coordinator: cli.community_shard_coordinator,
            native_inference_runtime: cli.native_inference_runtime,
            tokenizer_only: cli.tokenizer_only,
            enable_i16: cli.enable_i16,
            model_path: cli.model.as_deref(),
            tcp_rpc_listener: matches!(rpc_listener, rpc::RpcListen::Tcp(_)),
        },
    )
}

#[derive(Debug, thiserror::Error)]
enum FullWorkerModelLoadError {
    #[error("full integer worker model preparation canceled")]
    Cancelled,
    #[error(transparent)]
    Failed(#[from] anyhow::Error),
}

impl FullWorkerModelLoadError {
    fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }
}

fn prepare_full_integer_worker_model_blocking(
    model_path: &str,
    cancel: &std::sync::atomic::AtomicBool,
) -> std::result::Result<
    (
        arc_inference::model_artifact::ModelArtifactCommitment,
        arc_inference::cached_integer_model::CachedIntegerModel,
    ),
    FullWorkerModelLoadError,
> {
    if cancel.load(std::sync::atomic::Ordering::Acquire) {
        return Err(FullWorkerModelLoadError::Cancelled);
    }
    community_shard_cli::ensure_regular_model_file(Path::new(model_path))
        .context("cannot establish the exact --model artifact commitment")?;
    let artifact =
        match arc_inference::model_artifact::ModelArtifactCommitment::from_path_cancellable(
            model_path, cancel,
        ) {
            Ok(artifact) => artifact,
            Err(arc_inference::model_artifact::ModelArtifactLoadError::Cancelled) => {
                return Err(FullWorkerModelLoadError::Cancelled);
            }
            Err(arc_inference::model_artifact::ModelArtifactLoadError::Inference(error)) => {
                return Err(FullWorkerModelLoadError::Failed(
                    anyhow::Error::from(error)
                        .context("cannot establish the exact --model artifact commitment"),
                ));
            }
        };
    let mut model =
        match arc_inference::cached_integer_model::load_cached_model_canonical_i8_cancellable(
            model_path, cancel,
        ) {
            Ok(model) => model,
            Err(arc_inference::cached_integer_model::CanonicalModelLoadError::Cancelled) => {
                return Err(FullWorkerModelLoadError::Cancelled);
            }
            Err(arc_inference::cached_integer_model::CanonicalModelLoadError::Inference(error)) => {
                return Err(FullWorkerModelLoadError::Failed(
                    anyhow::Error::from(error).context(
                        "--full-integer-worker failed to load the deterministic integer model",
                    ),
                ));
            }
        };
    model.enforce_canonical_i8_profile();
    match artifact.verify_unchanged_cancellable(cancel) {
        Ok(()) => {}
        Err(arc_inference::model_artifact::ModelArtifactLoadError::Cancelled) => {
            return Err(FullWorkerModelLoadError::Cancelled);
        }
        Err(arc_inference::model_artifact::ModelArtifactLoadError::Inference(error)) => {
            return Err(FullWorkerModelLoadError::Failed(
                anyhow::Error::from(error)
                    .context("--model changed while the inference runtime was loading it"),
            ));
        }
    }
    if !model.has_all_transformer_layers() {
        let loaded = model
            .layers
            .iter()
            .filter(|layer| layer.is_loaded())
            .count();
        return Err(FullWorkerModelLoadError::Failed(anyhow::anyhow!(
            "--full-integer-worker loaded only {loaded}/{} transformer layers",
            model.config.n_layers
        )));
    }
    if !model.has_canonical_i8_profile() {
        return Err(FullWorkerModelLoadError::Failed(anyhow::anyhow!(
            "--full-integer-worker invariant failed: worker must use the canonical per-row INT8 profile and must not advertise shard ranges"
        )));
    }
    Ok((artifact, model))
}

fn log_full_integer_worker_model_loaded(
    model: &arc_inference::cached_integer_model::CachedIntegerModel,
    elapsed: std::time::Duration,
) {
    tracing::info!(
        profile = arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE,
        "Pinned full community worker to the validator-compatible reward profile"
    );
    let mb_held: usize = model
        .layers
        .iter()
        .filter(|layer| layer.is_loaded())
        .map(|layer| {
            layer.wq.memory_bytes()
                + layer.wk.memory_bytes()
                + layer.wv.memory_bytes()
                + layer.wo.memory_bytes()
                + layer.w_gate.memory_bytes()
                + layer.w_up.memory_bytes()
                + layer.w_down.memory_bytes()
        })
        .sum::<usize>()
        / (1024 * 1024);
    let layers_held = model
        .layers
        .iter()
        .filter(|layer| layer.is_loaded())
        .count();
    let kernels = arc_inference::canonical_simd::kernel_report();
    tracing::info!(
        one_token = kernels.one_token_label(),
        batched = kernels.batched_label(),
        pin_status = kernels.pin_status.label(),
        "Canonical INT8 projection kernels: {kernels}"
    );
    tracing::info!(
        "Model loaded in {:.1}s - {} layers held / {} total, {} MB shard weights, vocab {}",
        elapsed.as_secs_f64(),
        layers_held,
        model.config.n_layers,
        mb_held,
        model.config.vocab_size
    );
    tracing::info!(
        kernel = arc_inference::canonical_simd::effective_kernel_name(),
        source = arc_inference::canonical_simd::kernel_choice_source(),
        "Canonical INT8 projection kernel selected \
         (ARC_CANONICAL_KERNEL=scalar forces the scalar reference)"
    );
}

async fn stop_early_startup_and_join_watchers(
    startup_rpc_server: Option<arc_node::worker_startup::StartupRpcServer>,
    native_request_admission: &arc_node::native_inference::NativeRequestAdmission,
    shutdown_tx: &tokio::sync::watch::Sender<bool>,
    background_admission_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    drain_timeout: std::time::Duration,
) -> Result<()> {
    let mut cleanup_error = None::<anyhow::Error>;
    if let Some(server) = startup_rpc_server {
        match server.stop_bounded(drain_timeout).await {
            Ok(arc_node::worker_startup::StartupStopOutcome::Drained) => {}
            Ok(arc_node::worker_startup::StartupStopOutcome::ForcedCloseAfterTimeout {
                remaining_connections: 0,
                remaining_handlers: 0,
            }) => {
                tracing::warn!(
                    "startup loading RPC server timed out draining and force-closed stalled connections cleanly"
                );
            }
            Ok(arc_node::worker_startup::StartupStopOutcome::ForcedCloseAfterTimeout {
                remaining_connections,
                remaining_handlers,
            }) => {
                tracing::error!(
                    remaining_connections,
                    remaining_handlers,
                    "startup loading RPC server timed out draining with live connections or handlers remaining"
                );
                cleanup_error = Some(anyhow::anyhow!(
                    "startup loading RPC server did not drain cleanly ({remaining_connections} live connections, {remaining_handlers} live handlers remaining)"
                ));
            }
            Err(error) => {
                tracing::error!(%error, "startup loading RPC server stopped with error");
                cleanup_error =
                    Some(error.context("startup loading RPC server failed to stop cleanly"));
            }
        }
    }
    native_request_admission
        .worker_execution_gate()
        .commit_shutdown();
    let _ = background_admission_shutdown_tx.send(true);
    let _ = shutdown_tx.send(true);
    let _ = runtime_shutdown_tx.send(true);
    for task in runtime_tasks.drain(..) {
        if let Err(error) = task.await {
            tracing::warn!(%error, "startup watcher task failed to join during early abort");
            cleanup_error.get_or_insert_with(|| {
                anyhow::anyhow!("startup watcher task failed to join during early abort: {error}")
            });
        }
    }
    if let Some(error) = cleanup_error {
        return Err(error);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn complete_early_startup_cancellation(
    startup_rpc_server: Option<arc_node::worker_startup::StartupRpcServer>,
    state: &StateDB,
    native_request_admission: &arc_node::native_inference::NativeRequestAdmission,
    shutdown_requested: &std::sync::atomic::AtomicBool,
    shutdown_tx: &tokio::sync::watch::Sender<bool>,
    background_admission_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    desktop_shutdown_receipt: &std::sync::Mutex<Option<DesktopShutdownReceiptIdentity>>,
    drain_timeout: std::time::Duration,
) -> Result<bool> {
    stop_early_startup_and_join_watchers(
        startup_rpc_server,
        native_request_admission,
        shutdown_tx,
        background_admission_shutdown_tx,
        runtime_shutdown_tx,
        runtime_tasks,
        drain_timeout,
    )
    .await?;
    complete_startup_shutdown_if_requested(
        shutdown_requested,
        Some(state),
        desktop_shutdown_receipt,
    )
}

#[allow(clippy::too_many_arguments)]
async fn abort_early_startup_with_error(
    fatal_error: anyhow::Error,
    startup_rpc_server: Option<arc_node::worker_startup::StartupRpcServer>,
    eth_server_task: Option<tokio::task::JoinHandle<Result<()>>>,
    state: &StateDB,
    native_request_admission: &arc_node::native_inference::NativeRequestAdmission,
    shutdown_tx: &tokio::sync::watch::Sender<bool>,
    background_admission_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    drain_timeout: std::time::Duration,
) -> anyhow::Error {
    let cleanup_result = stop_early_startup_and_join_watchers(
        startup_rpc_server,
        native_request_admission,
        shutdown_tx,
        background_admission_shutdown_tx,
        runtime_shutdown_tx,
        runtime_tasks,
        drain_timeout,
    )
    .await;
    if let Some(task) = eth_server_task {
        match task.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, "ETH RPC server failed during early startup abort");
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "ETH RPC server task failed to join during early startup abort"
                );
            }
        }
    }
    if let Err(error) = state.try_sync_wal() {
        tracing::error!(%error, "WAL durability sync failed during early startup abort");
    }
    match cleanup_result {
        Ok(()) => fatal_error,
        Err(cleanup_error) => {
            let summary = fatal_error.to_string();
            fatal_error.context(format!(
                "{summary} (early startup cleanup failed: {cleanup_error})"
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn finalize_post_rpc_shutdown(
    rpc_result: Result<()>,
    eth_server_task: Option<tokio::task::JoinHandle<Result<()>>>,
    state: &StateDB,
    native_request_admission: &arc_node::native_inference::NativeRequestAdmission,
    shutdown_requested: &std::sync::atomic::AtomicBool,
    shutdown_tx: &tokio::sync::watch::Sender<bool>,
    background_admission_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_shutdown_tx: &tokio::sync::watch::Sender<bool>,
    runtime_tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    consensus_thread: Option<std::thread::JoinHandle<()>>,
    desktop_shutdown_receipt: &std::sync::Mutex<Option<DesktopShutdownReceiptIdentity>>,
    whole_worker_fatal_error: &std::sync::Mutex<Option<String>>,
) -> Result<bool> {
    if !shutdown_requested.load(std::sync::atomic::Ordering::SeqCst) {
        native_request_admission
            .worker_execution_gate()
            .commit_shutdown();
        let _ = background_admission_shutdown_tx.send(true);
        let _ = shutdown_tx.send(true);
        let _ = runtime_shutdown_tx.send(true);
        let eth_result = if let Some(task) = eth_server_task {
            match task.await {
                Ok(result) => result,
                Err(error) => Err(anyhow::anyhow!("ETH RPC server task join failed: {error}")),
            }
        } else {
            Ok(())
        };
        for task in runtime_tasks.drain(..) {
            if let Err(error) = task.await {
                tracing::warn!(
                    %error,
                    "node runtime task failed to join during RPC failure cleanup"
                );
            }
        }
        if let Some(thread) = consensus_thread {
            match tokio::task::spawn_blocking(move || thread.join()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    tracing::error!("consensus thread panicked during RPC failure cleanup");
                }
                Err(error) => {
                    tracing::error!(
                        %error,
                        "consensus thread join task failed during RPC failure cleanup"
                    );
                }
            }
        }
        let wal_result = state.try_sync_wal();
        if let Err(error) = &wal_result {
            tracing::error!(%error, "WAL durability sync failed during RPC failure cleanup");
        }
        rpc_result?;
        eth_result?;
        wal_result.context("WAL durability barrier failed during RPC failure cleanup")?;
        if let Some(error) = whole_worker_fatal_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            return Err(anyhow::anyhow!(error));
        }
        return Ok(false);
    }

    let eth_result = if let Some(task) = eth_server_task {
        match task.await {
            Ok(result) => result,
            Err(error) => Err(anyhow::anyhow!("ETH RPC server task join failed: {error}")),
        }
    } else {
        Ok(())
    };

    let _ = runtime_shutdown_tx.send(true);
    let mut runtime_join_error = None::<String>;
    for task in runtime_tasks.drain(..) {
        if let Err(error) = task.await
            && runtime_join_error.is_none()
        {
            runtime_join_error = Some(format!("node runtime task failed to join: {error}"));
        }
    }
    if let Some(thread) = consensus_thread {
        match tokio::task::spawn_blocking(move || thread.join()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => {
                runtime_join_error
                    .get_or_insert_with(|| "consensus thread panicked during shutdown".to_string());
            }
            Err(error) => {
                runtime_join_error.get_or_insert_with(|| {
                    format!("consensus thread join task failed during shutdown: {error}")
                });
            }
        }
    }

    let wal_result = state.try_sync_wal();
    if shutdown_exit_code(&wal_result) != 0 {
        let error = wal_result.expect_err("nonzero shutdown status requires WAL failure");
        tracing::error!(%error, "shutdown WAL durability barrier failed");
        return Err(anyhow::anyhow!(
            "shutdown WAL durability barrier failed: {error}"
        ));
    }
    rpc_result?;
    eth_result?;
    if let Some(error) = runtime_join_error {
        return Err(anyhow::anyhow!(error));
    }
    if let Some(error) = whole_worker_fatal_error
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        tracing::error!(
            %error,
            "whole-model community worker reported a fatal attestation error while draining; withholding clean desktop shutdown receipt"
        );
        return Err(anyhow::anyhow!(error));
    }
    if let Some(receipt) = desktop_shutdown_receipt
        .lock()
        .map_err(|_| anyhow::anyhow!("desktop shutdown receipt lock was poisoned"))?
        .take()
    {
        receipt.acknowledge()?;
    }
    Ok(true)
}

fn p2p_listen_ip(
    p2p_port: u16,
    benchmark_mode: bool,
    insecure_dev_validator_seed: bool,
) -> std::net::Ipv4Addr {
    if p2p_port == 0 || benchmark_mode || insecure_dev_validator_seed {
        std::net::Ipv4Addr::LOCALHOST
    } else {
        std::net::Ipv4Addr::UNSPECIFIED
    }
}

fn install_startup_consensus_domains(
    engine: &arc_consensus::ConsensusEngine,
    genesis_hash: Hash256,
    recovery_domain: Option<arc_consensus::ConsensusDomain>,
) -> std::result::Result<(), arc_consensus::ConsensusError> {
    if let Some(domain) = recovery_domain {
        engine.install_consensus_domain(domain)
    } else {
        let epoch = engine.frozen_validator_set().epoch;
        engine.install_certificate_domain(arc_consensus::ConsensusDomain::new(
            genesis_hash,
            0,
            epoch,
        ))
    }
}

#[cfg(windows)]
fn main() -> Result<()> {
    let node = std::thread::Builder::new()
        .name("arc-node-main".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(run_arc_node)
        .context("failed to start the Windows ARC node runtime thread")?;
    match node.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[cfg(not(windows))]
fn main() -> Result<()> {
    run_arc_node()
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn run_arc_node() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("arc=info".parse()?))
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();

    let mut cli = Cli::parse();
    let transport_wire_policy = Arc::new(arc_net::transport::TransportWirePolicy::new(
        cli.legacy_v3_wire,
    ));

    if let Some(peer) = &cli.sync_from {
        bail!(
            "--sync-from {peer} uses the retired unauthenticated snapshot protocol; import the published quorum-certified ARCCHKPT with --recovery-checkpoint and --approved-recovery-manifest-hash"
        );
    }

    #[cfg(feature = "benchmark-tools")]
    if cli.benchmark && (cli.community || cli.community_mode) {
        bail!("--benchmark cannot be combined with community modes");
    }

    if let Some(command) = cli.operator_command.take() {
        run_operator_command(command).await?;
        return Ok(());
    }

    let native_request_admission =
        Arc::new(arc_node::native_inference::NativeRequestAdmission::new(
            cli.enable_native_inference_requests,
        ));

    let shutdown_requested = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (background_admission_shutdown_tx, background_admission_shutdown_rx) =
        tokio::sync::watch::channel(false);
    let (runtime_shutdown_tx, runtime_shutdown_rx) = tokio::sync::watch::channel(false);
    let desktop_shutdown_receipt = Arc::new(std::sync::Mutex::new(
        None::<DesktopShutdownReceiptIdentity>,
    ));
    {
        let shutdown_requested = shutdown_requested.clone();
        let shutdown_tx = shutdown_tx.clone();
        let background_admission_shutdown_tx = background_admission_shutdown_tx.clone();
        let shutdown_worker_execution_gate = native_request_admission.worker_execution_gate();
        tokio::spawn(async move {
            match tokio::signal::ctrl_c().await {
                Ok(()) => {
                    tracing::info!(
                        "SIGINT received - stopping HTTP/background admission and draining active work"
                    );
                    shutdown_worker_execution_gate.commit_shutdown();
                    broadcast_node_shutdown(
                        &shutdown_requested,
                        &shutdown_tx,
                        &background_admission_shutdown_tx,
                    );
                }
                Err(error) => tracing::warn!(%error, "failed to install SIGINT handler"),
            }
        });
    }
    #[cfg(unix)]
    {
        let shutdown_requested = shutdown_requested.clone();
        let shutdown_tx = shutdown_tx.clone();
        let background_admission_shutdown_tx = background_admission_shutdown_tx.clone();
        let shutdown_worker_execution_gate = native_request_admission.worker_execution_gate();
        spawn_sigterm_thread(spawn_runtime_heartbeat(), move || {
            tracing::info!(
                "SIGTERM received - stopping HTTP/background admission and draining active work"
            );
            shutdown_worker_execution_gate.commit_shutdown();
            broadcast_node_shutdown(
                &shutdown_requested,
                &shutdown_tx,
                &background_admission_shutdown_tx,
            );
        })
        .context("failed to install SIGTERM handler before node initialization")?;
    }
    tokio::task::yield_now().await;
    tracing::info!("lifecycle signal handlers armed before node initialization");
    let mut runtime_tasks = Vec::<tokio::task::JoinHandle<()>>::new();

    validate_model_discovery_policy(&cli)?;
    if cli.community {
        if cli.stake != 0 {
            tracing::info!(
                "--community: overriding --stake {} to 0 (community workers are stake-0)",
                cli.stake
            );
            cli.stake = 0;
        }
        cli.community_mode = true;
    }
    if should_auto_discover_model(&cli)? {
        cli.model = auto_discover_model();
        if cli.model.is_none() && cli.community {
            cli.model = auto_download_model(&shutdown_requested).await;
        }
        match &cli.model {
            Some(p) => tracing::info!("community mode: model at {}", p),
            None => {
                tracing::warn!(
                    "community mode: no GGUF model found and auto-download did not succeed."
                );
                tracing::warn!("  Place a Llama-2-7B Q4_K_M GGUF (~4.08 GB) at one of:");
                tracing::warn!("    ./llama2-7b.gguf");
                tracing::warn!("    $HOME/.arc-models/llama2-7b.gguf");
                tracing::warn!("    /opt/arc/llama2-7b.gguf");
                tracing::warn!(
                    "  Expected sha256: 08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa"
                );
                tracing::warn!(
                    "  Manual download: huggingface-cli download TheBloke/Llama-2-7B-Chat-GGUF llama-2-7b-chat.Q4_K_M.gguf --local-dir $HOME/.arc-models"
                );
                tracing::warn!(
                    "  Then verify the expected SHA-256 and move llama-2-7b-chat.Q4_K_M.gguf to $HOME/.arc-models/llama2-7b.gguf"
                );
                tracing::warn!(
                    "  Continuing in community routing mode (registered with seeds, no local inference)."
                );
            }
        }
    } else if cli.no_model_autodiscovery {
        tracing::info!(
            "--no-model-autodiscovery: skipping default-path model discovery and auto-download"
        );
    }
    if complete_startup_shutdown_if_requested(&shutdown_requested, None, &desktop_shutdown_receipt)?
    {
        return Ok(());
    }

    let matches = Cli::command().get_matches_from(std::env::args_os());

    let mut node_cfg = if let Some(config_path) = &cli.config {
        let cfg = config::load_config(config_path)?;
        tracing::info!("Loaded node config from {}", config_path);
        cfg
    } else {
        config::NodeConfig::default()
    };

    let rpc_addr = if matches.value_source("rpc") == Some(clap::parser::ValueSource::CommandLine) {
        cli.rpc.clone()
    } else {
        node_cfg.rpc.listen.clone()
    };
    #[cfg(unix)]
    let rpc_listener = if let Some(path) = &cli.rpc_unix {
        rpc::RpcListen::Unix(path.clone())
    } else {
        rpc::RpcListen::Tcp(rpc_addr.clone())
    };
    #[cfg(not(unix))]
    let rpc_listener = if cli.rpc_unix.is_some() {
        anyhow::bail!("--rpc-unix requires a Unix host")
    } else {
        rpc::RpcListen::Tcp(rpc_addr.clone())
    };

    let p2p_port =
        if matches.value_source("p2p_port") == Some(clap::parser::ValueSource::CommandLine) {
            cli.p2p_port
        } else {
            node_cfg.p2p.port
        };

    let stake = if cli.community
        || matches.value_source("stake") == Some(clap::parser::ValueSource::CommandLine)
    {
        cli.stake
    } else {
        node_cfg.validator.stake
    };

    let data_dir =
        if matches.value_source("data_dir") == Some(clap::parser::ValueSource::CommandLine) {
            cli.data_dir.clone()
        } else {
            node_cfg.storage.data_dir.clone()
        };
    let desktop_lifecycle_nonce = cli.desktop_lifecycle_nonce;
    let mut data_dir_lock =
        acquire_node_data_dir_lock(Path::new(&data_dir), desktop_lifecycle_nonce.as_ref())?;
    let desktop_shutdown_control = prepare_desktop_shutdown_control(
        Path::new(&data_dir),
        cli.desktop_shutdown_token_file.as_deref(),
        cli.genesis.as_deref().map(Path::new),
    )?;
    if let Some(control) = desktop_shutdown_control.clone() {
        let quiescence_control = control.clone();
        let shutdown_worker_execution_gate = native_request_admission.worker_execution_gate();
        let shutdown_requested = shutdown_requested.clone();
        let shutdown_tx = shutdown_tx.clone();
        let background_admission_shutdown_tx = background_admission_shutdown_tx.clone();
        let http_shutdown = shutdown_rx.clone();
        let receipt_slot = desktop_shutdown_receipt.clone();
        runtime_tasks.push(tokio::spawn(async move {
            if let Some(receipt) =
                wait_for_authenticated_desktop_shutdown(control, http_shutdown).await
            {
                match receipt_slot.lock() {
                    Ok(mut slot) => *slot = Some(receipt),
                    Err(_) => {
                        tracing::error!("desktop shutdown receipt lock was poisoned");
                        return;
                    }
                }
                tracing::info!(
                    "authenticated local desktop shutdown requested - stopping HTTP/background admission and draining active work"
                );
                shutdown_worker_execution_gate.commit_shutdown();
                broadcast_node_shutdown(
                    &shutdown_requested,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                );
            }
        }));
        let quiescence_admission = native_request_admission.clone();
        let quiescence_shutdown = shutdown_rx.clone();
        runtime_tasks.push(tokio::spawn(async move {
            wait_for_desktop_worker_quiescence(
                quiescence_control,
                quiescence_admission,
                quiescence_shutdown,
            )
            .await;
        }));
        tokio::task::yield_now().await;
        tracing::info!("authenticated desktop shutdown watcher armed before persistent state");
    }
    if complete_startup_shutdown_if_requested(&shutdown_requested, None, &desktop_shutdown_receipt)?
    {
        return Ok(());
    }

    let min_stake =
        if matches.value_source("min_stake") == Some(clap::parser::ValueSource::CommandLine) {
            cli.min_stake
        } else {
            node_cfg.validator.min_stake
        };

    let validator_key_file = match matches.value_source("validator_key_file") {
        Some(clap::parser::ValueSource::CommandLine)
        | Some(clap::parser::ValueSource::EnvVariable) => cli.validator_key_file.clone(),
        _ => node_cfg.validator.key_file.clone(),
    };
    let mut validator_seed = match matches.value_source("validator_seed") {
        Some(clap::parser::ValueSource::CommandLine)
        | Some(clap::parser::ValueSource::EnvVariable) => cli.validator_seed.clone(),
        _ => node_cfg.validator.seed.clone(),
    };

    let eth_rpc_port =
        if matches.value_source("eth_rpc_port") == Some(clap::parser::ValueSource::CommandLine) {
            cli.eth_rpc_port
        } else {
            node_cfg.rpc.eth_port
        };

    let mut peers = if !cli.peers.is_empty() {
        cli.peers.clone()
    } else {
        node_cfg.p2p.peers.clone()
    };

    if let Some(ref seeds_path) = cli.seeds_file {
        match std::fs::read_to_string(seeds_path) {
            Ok(contents) => {
                let seed_peers: Vec<String> = contents
                    .lines()
                    .map(|l| l.split('#').next().unwrap_or("").trim())
                    .filter(|l| !l.is_empty())
                    .map(|l| l.to_string())
                    .collect();
                tracing::info!("Loaded {} seeds from {}", seed_peers.len(), seeds_path);
                peers.extend(seed_peers);
            }
            Err(e) => {
                tracing::warn!("Failed to read seeds file {}: {}", seeds_path, e);
            }
        }
    }

    peers.sort();
    peers.dedup();

    let raw_community_rpc_urls = if !cli.community_rpc_urls.is_empty() {
        cli.community_rpc_urls.clone()
    } else {
        node_cfg.community.rpc_urls.clone()
    };
    let benchmark_mode = benchmark_mode_enabled(&cli);
    #[cfg(feature = "benchmark-tools")]
    validate_benchmark_runtime(&cli, &rpc_addr, &peers, &raw_community_rpc_urls, stake)?;
    let allow_ephemeral_observer = validate_identity_runtime(
        &cli,
        &rpc_addr,
        &peers,
        &raw_community_rpc_urls,
        validator_key_file.is_some(),
        validator_seed.is_some(),
        stake,
    )?;
    let allow_insecure_community_rpc = if matches.value_source("allow_insecure_community_rpc")
        == Some(clap::parser::ValueSource::CommandLine)
    {
        cli.allow_insecure_community_rpc
    } else {
        node_cfg.community.allow_insecure_remote_http
    };
    let community_rpc_bases =
        rpc::validate_community_rpc_bases(&raw_community_rpc_urls, allow_insecure_community_rpc)
            .map_err(anyhow::Error::msg)
            .context("invalid community RPC configuration")?;
    validate_full_integer_worker_role(&cli, stake, &community_rpc_bases)?;
    let integrated_shard_threads =
        resolve_integrated_shard_threads(matches.value_source("threads"), cli.threads);
    let mut integrated_shard_launch = validate_community_shard_worker_role(
        &cli,
        stake,
        &community_rpc_bases,
        allow_insecure_community_rpc,
        integrated_shard_threads,
        community_shard_cli::host_available_parallelism(),
    )?;
    if let Some((spec, _)) = integrated_shard_launch.as_ref() {
        community_shard_cli::configure_global_rayon_pool(spec.threads)?;
    }
    let mut raw_coordinator_rpc_bases = community_rpc_bases.clone();
    for shard_host in &cli.shard_hosts {
        let shard_host = shard_host.trim();
        if shard_host.is_empty() {
            continue;
        }
        raw_coordinator_rpc_bases.push(if shard_host.contains("://") {
            shard_host.to_string()
        } else if shard_host.contains(':') {
            format!("http://{shard_host}")
        } else {
            format!("http://{shard_host}:9090")
        });
    }
    let coordinator_rpc_bases =
        rpc::validate_community_rpc_bases(&raw_coordinator_rpc_bases, allow_insecure_community_rpc)
            .map_err(anyhow::Error::msg)
            .context("invalid coordinator/shard RPC configuration")?;
    if allow_insecure_community_rpc {
        tracing::warn!(
            "INSECURE DEV OVERRIDE: remote plaintext community RPC is allowed; never use this on a public or value-bearing network"
        );
    }
    if cli.enable_community_rewards_v1
        && community_rpc_bases.len() < arc_types::transaction::COMMUNITY_REWARD_APPROVALS_REQUIRED
    {
        bail!(
            "--enable-community-rewards-v1 requires at least five explicit --community-rpc-url HTTPS origins for five-of-six approval collection"
        );
    }

    #[cfg(feature = "benchmark-tools")]
    let _bench_batch =
        if matches.value_source("bench_batch") == Some(clap::parser::ValueSource::CommandLine) {
            cli.bench_batch
        } else {
            node_cfg.benchmark.batch_size
        };

    #[cfg(feature = "benchmark-tools")]
    let _bench_interval =
        if matches.value_source("bench_interval") == Some(clap::parser::ValueSource::CommandLine) {
            cli.bench_interval
        } else {
            node_cfg.benchmark.interval_ms
        };

    #[cfg(feature = "benchmark-tools")]
    let bench_sender_start = if matches.value_source("bench_sender_start")
        == Some(clap::parser::ValueSource::CommandLine)
    {
        cli.bench_sender_start
    } else {
        node_cfg.benchmark.sender_start
    };

    #[cfg(feature = "benchmark-tools")]
    let bench_sender_count = if matches.value_source("bench_sender_count")
        == Some(clap::parser::ValueSource::CommandLine)
    {
        cli.bench_sender_count
    } else {
        node_cfg.benchmark.sender_count
    };

    #[cfg(feature = "benchmark-tools")]
    let bench_sign_threads = if matches.value_source("bench_sign_threads")
        == Some(clap::parser::ValueSource::CommandLine)
    {
        cli.bench_sign_threads
    } else {
        node_cfg.benchmark.sign_threads
    };

    #[cfg(feature = "benchmark-tools")]
    let bench_rayon_threads = if matches.value_source("bench_rayon_threads")
        == Some(clap::parser::ValueSource::CommandLine)
    {
        cli.bench_rayon_threads
    } else {
        node_cfg.benchmark.rayon_threads
    };

    #[cfg(feature = "benchmark-tools")]
    if benchmark_mode {
        rayon::ThreadPoolBuilder::new()
            .num_threads(bench_rayon_threads)
            .build_global()
            .ok();
    }

    let community_mode_intent = cli.community || cli.community_mode || stake == 0;
    if !community_mode_intent && stake < min_stake {
        eprintln!(
            "Error: stake {} ARC is below the minimum required {} ARC",
            stake, min_stake
        );
        std::process::exit(1);
    }

    let genesis_cfg = cli
        .genesis
        .as_deref()
        .map(config::load_genesis)
        .transpose()
        .context("validator startup cannot continue with the configured genesis")?;
    let migration_observer =
        is_genesis_migration_observer(genesis_cfg.as_ref(), stake, cli.insecure_dev_validator_seed);
    let (mut genesis_validators, genesis_hash) = match genesis_cfg.as_ref() {
        Some(genesis) if migration_observer => {
            (Vec::new(), genesis.migration_observer_network_hash()?)
        }
        Some(genesis) => (
            genesis.validated_validator_set(cli.insecure_dev_validator_seed)?,
            genesis.network_hash(cli.insecure_dev_validator_seed)?,
        ),
        None => (Vec::new(), Block::genesis().hash),
    };
    let chain_participation_enabled =
        chain_participation_allowed(stake, migration_observer, cli.insecure_dev_validator_seed);
    if migration_observer {
        tracing::warn!("╔══════════════════════════════════════════════════════════════╗");
        tracing::warn!("║  VALIDATOR-SET MIGRATION PENDING: COMMUNITY OBSERVER MODE   ║");
        tracing::warn!("╚══════════════════════════════════════════════════════════════╝");
        tracing::warn!(
            "Stake-zero community inference remains enabled, but chain P2P, consensus, and on-chain voting are disabled until genesis contains the approved public validator addresses and validator_set_complete = true."
        );
    }

    let identity = validator_identity::resolve_identity(
        validator_key_file.as_deref().map(Path::new),
        validator_seed.as_deref(),
        stake,
        cli.insecure_dev_validator_seed,
        allow_ephemeral_observer,
    )
    .context("failed to establish validator signing identity")?;
    let validator_address = identity.keypair.address();
    let identity_source = identity.source;
    let validator_keypair = identity.keypair;
    if let Some((spec, validated)) = integrated_shard_launch.as_mut() {
        let worker_id = format!("0x{}", hex::encode(validator_address.0));
        let (public_worker_name, rejected_nickname) =
            community_registration_name(&worker_id, cli.node_name.as_deref());
        if let Some(reason) = rejected_nickname {
            tracing::warn!(
                public_name = %public_worker_name,
                reason,
                "--node-name is not used on public community scoreboards"
            );
        }
        spec.worker_name = public_worker_name;
        *validated = community_shard_cli::validate_launch_spec_with_parallelism(
            spec,
            community_shard_cli::host_available_parallelism(),
        )?;
    }

    if stake > 0 {
        match genesis_cfg.as_ref() {
            Some(genesis) => {
                if genesis.chain.validator_set_complete
                    && identity_source != validator_identity::IdentitySource::Keyfile
                {
                    bail!(
                        "a complete/production genesis requires a mode-0600 Ed25519 validator keyfile; insecure seed-derived identities are forbidden even when the dev flag is present"
                    );
                }
                config::verify_staked_identity(&genesis_validators, validator_address, stake)?;
            }
            None if cli.insecure_dev_validator_seed => {
                genesis_validators.push((validator_address, stake));
                config::verify_staked_identity(&genesis_validators, validator_address, stake)?;
            }
            None => bail!(
                "staked validators require --genesis <path> with validator_set_complete = true and an entry matching the keyfile's public address and configured stake"
            ),
        }
    }

    if let Some(seed) = validator_seed.as_mut() {
        seed.zeroize();
    }
    if let Some(seed) = cli.validator_seed.as_mut() {
        seed.zeroize();
    }
    if let Some(seed) = node_cfg.validator.seed.as_mut() {
        seed.zeroize();
    }

    if cli.insecure_dev_validator_seed {
        tracing::warn!("╔══════════════════════════════════════════════════════════════╗");
        tracing::warn!("║  INSECURE DISPOSABLE DEVELOPMENT VALIDATOR MODE             ║");
        tracing::warn!("║  NEVER USE THIS MODE ON A PUBLIC OR VALUE-BEARING NETWORK   ║");
        tracing::warn!("╚══════════════════════════════════════════════════════════════╝");
    }

    tokio::task::yield_now().await;
    if complete_startup_shutdown_if_requested(&shutdown_requested, None, &desktop_shutdown_receipt)?
    {
        return Ok(());
    }

    let early_worker_role =
        early_worker_startup_role_for_cli(&cli, stake, chain_participation_enabled, &rpc_listener);

    let mut model_artifact = if cli.community_shard_worker
        || matches!(
            early_worker_role,
            Some(arc_node::worker_startup::EarlyWorkerStartupRole::FullIntegerWorker)
        ) {
        None
    } else {
        cli.model
            .as_deref()
            .map(arc_inference::model_artifact::ModelArtifactCommitment::from_path)
            .transpose()
            .context("cannot establish the exact --model artifact commitment")?
    };
    let mut model_artifact_id = model_artifact.as_ref().map(|artifact| artifact.model_id());
    match early_worker_role {
        Some(arc_node::worker_startup::EarlyWorkerStartupRole::FullIntegerWorker) => {
            if let Some(path) = cli.model.as_deref() {
                community_shard_cli::ensure_regular_model_file(Path::new(path))?;
            }
        }
        Some(arc_node::worker_startup::EarlyWorkerStartupRole::CommunityShardWorker) => {
            let (spec, validated) = integrated_shard_launch
                .as_ref()
                .expect("--community-shard-worker launch spec validated above");
            let _ = community_shard_cli::prevalidate_early_shard_model_header(spec, validated)?;
        }
        None => {}
    }
    let model_shape = if cli.community_shard_worker {
        None
    } else {
        match cli.model.as_deref() {
            Some(path) if !path.ends_with(".arc-int8") => {
                let shape = arc_inference::gguf_meta::read_shape_from_path(Path::new(path))
                    .context("cannot read the --model GGUF header")?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "the --model GGUF header names no architecture and block count"
                        )
                    })?;
                if arc_inference::gguf_meta::supported_adapter(&shape.architecture).is_none() {
                    anyhow::bail!(
                        "--model is a '{}' model ({} blocks); this build has a conformant integer \
                         adapter only for: llama",
                        shape.architecture,
                        shape.block_count
                    );
                }
                Some(shape)
            }
            _ => None,
        }
    };

    if cli.auto_shard_join
        && stake > 0
        && cli.model.is_some()
        && cli.shard_ranges.is_empty()
        && cli.shard_start.is_none()
        && cli.shard_end.is_none()
    {
        let advertised_socket = advertised_shard_rpc_origin(&cli, &rpc_addr)?;
        let joined = match model_shape.as_ref() {
            Some(shape) => {
                auto_shard_join(
                    &cli,
                    coordinator_rpc_bases
                        .first()
                        .map(String::as_str)
                        .unwrap_or(""),
                    &advertised_socket,
                    model_artifact_id.expect("--model commitment established above"),
                    shape,
                    arc_inference::gguf_meta::supported_adapter(&shape.architecture)
                        .expect("unsupported architectures were refused above"),
                )
                .await
            }
            None => {
                tracing::warn!(
                    "auto-shard needs a GGUF --model whose header states its shape; not joining"
                );
                None
            }
        };
        match joined {
            Some((start, end)) => {
                tracing::info!(
                    "auto-shard: seed assigned this validator layers [{}, {}) — loading shard",
                    start,
                    end
                );
                cli.shard_ranges.push(format!("{}:{}", start, end));
            }
            None => {
                tracing::info!(
                    "auto-shard: no assignment received; loading FULL model. \
                     Pass --shard-range a:b to override, or check seed connectivity."
                );
            }
        }
    }

    if stake > 0 && !peers.is_empty() {
        let public_peers: Vec<&String> = peers
            .iter()
            .filter(|p| {
                let host = p.split(':').next().unwrap_or("");
                !(host.starts_with("127.")
                    || host.starts_with("10.")
                    || host.starts_with("192.168.")
                    || host == "localhost"
                    || host.is_empty())
            })
            .collect();
        if !public_peers.is_empty() {
            tracing::warn!("╔══════════════════════════════════════════════════════════════╗");
            tracing::warn!("║  NONZERO STAKE AGAINST A PUBLIC NETWORK                     ║");
            tracing::warn!("╚══════════════════════════════════════════════════════════════╝");
            tracing::warn!(
                "  --stake {} against {} non-local peer(s).",
                stake,
                public_peers.len()
            );
            tracing::warn!("  This value does not grant validator membership or voting power.");
            tracing::warn!("  Consensus uses only the approved genesis/checkpoint set.");
            tracing::warn!("  A configured validator must use the exact approved stake.");
            tracing::warn!("  If you meant to contribute compute, not consensus: use --community");
            tracing::warn!("  (or --stake 0). Continuing in 5s...");
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
    }

    let tier = arc_consensus::StakeTier::from_stake(stake)
        .map(|t| format!("{:?}", t))
        .unwrap_or_else(|| "Below minimum".to_string());

    tracing::info!("╔═══════════════════════════════════════╗");
    tracing::info!("║   ARC Chain - Agent Runtime Chain     ║");
    tracing::info!("║   ARC Node v{:<26}║", env!("CARGO_PKG_VERSION"));
    arc_node::build_identity::begin();
    tracing::info!("╚═══════════════════════════════════════╝");
    tracing::info!("Validator  : {}", validator_address);
    tracing::info!(
        "Identity   : {}",
        match identity_source {
            validator_identity::IdentitySource::Keyfile => "Ed25519 keyfile",
            validator_identity::IdentitySource::InsecureDevelopmentSeed => {
                "INSECURE development seed"
            }
            validator_identity::IdentitySource::EphemeralLoopbackObserver => {
                "ephemeral loopback observer (changes on restart)"
            }
        }
    );
    tracing::info!("Stake      : {} ARC ({})", stake, tier);
    match &rpc_listener {
        rpc::RpcListen::Tcp(address) => tracing::info!("RPC        : {}", address),
        #[cfg(unix)]
        rpc::RpcListen::Unix(path) => tracing::info!("RPC Unix   : {}", path.display()),
    }
    tracing::info!("P2P port   : {}", p2p_port);
    tracing::info!("Data dir   : {}", data_dir);
    if let Some(config_path) = &cli.config {
        tracing::info!("Config     : {}", config_path);
    }
    if let Some(genesis_path) = &cli.genesis {
        tracing::info!("Genesis    : {}", genesis_path);
    }
    if !peers.is_empty() {
        tracing::info!("Peers      : {:?}", peers);
    }

    let genesis_chain_identity: Option<rpc::ChainIdentity> =
        genesis_cfg.as_ref().map(|cfg| rpc::ChainIdentity {
            name: cfg.chain.name.clone(),
            chain_id: cfg.chain.chain_id.clone(),
        });

    let genesis_accounts: Vec<(Hash256, u64)> = if let Some(genesis_cfg) = genesis_cfg.as_ref() {
        tracing::info!(
            "Genesis: {} ({} accounts, {} validators)",
            genesis_cfg.chain.name,
            genesis_cfg.accounts.len(),
            genesis_cfg.validators.len(),
        );
        genesis_cfg
            .accounts
            .iter()
            .map(|a| {
                let mut bytes = [0u8; 32];
                hex::decode_to_slice(&a.address, &mut bytes).unwrap_or_else(|e| {
                    eprintln!("Invalid genesis account address '{}': {}", a.address, e);
                    std::process::exit(1);
                });
                (Hash256(bytes), a.balance)
            })
            .collect()
    } else if benchmark_mode {
        #[cfg(feature = "benchmark-tools")]
        {
            (0..100u8)
                .map(|i| (arc_crypto::benchmark_address(i), 1_000_000_000_000))
                .collect()
        }
        #[cfg(not(feature = "benchmark-tools"))]
        {
            bail!("benchmark mode is unavailable in this default build")
        }
    } else {
        (0..100u8)
            .map(|i| (hash_bytes(&[i]), 1_000_000_000_000))
            .collect()
    };

    if complete_startup_shutdown_if_requested(&shutdown_requested, None, &desktop_shutdown_receipt)?
    {
        return Ok(());
    }
    let state = Arc::new({
        let reward_activation_height = genesis_cfg
            .as_ref()
            .and_then(|config| config.chain.community_rewards_v1_activation_height);
        if cli.recovery_checkpoint.is_some() && genesis_cfg.is_none() {
            bail!(
                "--recovery-checkpoint requires --genesis with the complete approved validator set"
            );
        }
        if cli.recovery_checkpoint.is_none() && cli.approved_recovery_manifest_hash.is_some() {
            bail!(
                "--approved-recovery-manifest-hash is valid only with --recovery-checkpoint; an already-active data directory reads its pinned recovery.active marker"
            );
        }
        let recovery_import = match (
            cli.recovery_checkpoint.as_ref(),
            cli.approved_recovery_manifest_hash.as_deref(),
        ) {
            (Some(path), Some(approved)) => Some(arc_state::recovery::RecoveryImport {
                checkpoint_path: path.into(),
                approved_manifest_hash: Hash256::from_hex(approved).map_err(|_| {
                    anyhow::anyhow!(
                        "--approved-recovery-manifest-hash must be exactly 32 bytes of hex"
                    )
                })?,
            }),
            (Some(_), None) => bail!(
                "--recovery-checkpoint requires --approved-recovery-manifest-hash from the out-of-band GO decision"
            ),
            (None, _) => None,
        };
        let recovery_network = arc_state::recovery::RecoveryNetworkPolicy {
            chain_id: genesis_cfg
                .as_ref()
                .map(|config| config.chain.chain_id.clone())
                .unwrap_or_else(|| "0x415243".to_string()),
            genesis_hash,
            recovery_epoch: cli.recovery_epoch,
            validator_set_id: cli.validator_set_id,
            validators: genesis_validators.clone(),
            community_rewards_v1_activation_height: reward_activation_height,
        };
        let mut db = StateDB::with_genesis_persistent_recovery_in_prepared_directory(
            &genesis_accounts,
            data_dir_lock.prepared_directory(),
            recovery_network,
            recovery_import,
        )
        .context("failed to initialize genesis/recovery-bound persistent state")?;
        if cli.legacy_v3_wire {
            validate_legacy_v3_wire_state(
                db.active_protocol_version().major,
                db.try_native_inference_context()?.is_some(),
                db.native_migration().is_some(),
            )?;
        }
        data_dir_lock.finish_persistent_state_startup();
        db.set_community_rewards_v1_activation_height(reward_activation_height);
        match reward_activation_height {
            Some(height) => tracing::info!(
                height,
                "Community reward v1 consensus activation is committed by genesis"
            ),
            None => tracing::info!(
                "Community reward v1 consensus activation is absent; tx 0x25 is disabled"
            ),
        }
        if let Some(context) = db.recovery_context() {
            let manifest_hash = db
                .recovery_manifest_hash()
                .expect("recovery context always has a manifest hash");
            tracing::info!(
                recovery_epoch = context.recovery_epoch,
                validator_set_id = context.validator_set_id,
                checkpoint = %manifest_hash,
                transition_height = db.height(),
                "Quorum-certified ARCCHKPT recovery is active"
            );
        }
        if cli.archive {
            let history_complete = db.enable_archive_mode();
            tracing::info!(
                history_complete_since_v3_recovery = history_complete,
                "Archive mode ENABLED - no future pruning; historical completeness reported only after full v3 index verification"
            );
        }
        prepare_replayed_consensus_state(&db, &genesis_validators)?;
        db
    });

    rebuild_replayed_derived_indexes(&state);
    if complete_startup_shutdown_if_requested(
        &shutdown_requested,
        Some(state.as_ref()),
        &desktop_shutdown_receipt,
    )? {
        return Ok(());
    }
    validate_community_rewards_v1_state(
        cli.enable_community_rewards_v1,
        state.community_rewards_v1_activation_height(),
    )?;
    if let Some((spec, _)) = integrated_shard_launch.as_ref() {
        let local_recovery_domain = state
            .recovery_context()
            .map(|context| context.domain_hash());
        validate_pinned_shard_transaction_domain(spec.transaction_domain, local_recovery_domain)?;
    }

    if complete_startup_shutdown_if_requested(
        &shutdown_requested,
        Some(state.as_ref()),
        &desktop_shutdown_receipt,
    )? {
        return Ok(());
    }

    if cli.print_migration_record {
        let activation_path = cli
            .native_inference_activation
            .as_ref()
            .expect("clap requires --native-inference-activation");
        let at = cli
            .migration_activation_height
            .expect("clap requires --migration-activation-height");
        let request = arc_node::native_inference::load_activation_request(activation_path)
            .map_err(|e| anyhow::anyhow!("--print-migration-record: {e}"))?;
        let context =
            arc_node::native_inference::assemble_activation_context(state.as_ref(), &request)
                .map_err(|e| anyhow::anyhow!("--print-migration-record: {e}"))?;
        let commitment = context
            .commitment()
            .map_err(|e| anyhow::anyhow!("--print-migration-record: {e}"))?;
        let recovery = state.recovery_context().ok_or_else(|| {
            anyhow::anyhow!(
                "--print-migration-record: this chain carries no recovery context, so it is not \
                 an existing recovered chain and needs no migration record; activate it at \
                 genesis instead"
            )
        })?;
        if at <= state.height() {
            bail!(
                "--print-migration-record: height {at} is not ahead of this chain, which is at \
                 {}; a coordinated activation must be in the future for every validator",
                state.height()
            );
        }
        let section = serde_json::json!({
            "migration": {
                "chain_genesis": recovery.genesis_hash.to_hex(),
                "recovery_epoch": recovery.recovery_epoch,
                "validator_set_id": recovery.validator_set_id,
                "activation_height": at,
                "context_commitment": commitment.to_hex(),
            }
        });
        println!("{}", serde_json::to_string_pretty(&section)?);
        eprintln!(
            "Derived from chain height {} with {} committee members. Give this SAME section to \
             every validator; a validator with a different one cannot activate and will stop at \
             height {at}.",
            state.height(),
            context.members.len()
        );
        return Ok(());
    }

    if let Some(activation_path) = cli.native_inference_activation.as_ref() {
        match arc_node::native_inference::activate_native_inference_from_config(
            state.as_ref(),
            activation_path,
        ) {
            Ok(commitment) => {
                tracing::warn!(
                    "PRIVATE protocol-4 native inference ACTIVATED from {} (commitment {}). \
                     Private genesis-only capability; production model execution remains \
                     behind separate artifact qualification.",
                    activation_path.display(),
                    commitment.to_hex()
                );
            }
            Err(
                error @ arc_node::native_inference::ActivationConfigError::MigrationPending {
                    ..
                },
            ) => {
                tracing::warn!(
                    "native inference migration is authorised and waiting: {error} (from {})",
                    activation_path.display()
                );
            }
            Err(
                error @ arc_node::native_inference::ActivationConfigError::BindingUpdatePending {
                    ..
                },
            ) => {
                tracing::warn!(
                    "native inference binding update is authorised and waiting: {error} (from {})",
                    activation_path.display()
                );
            }
            Err(error) => {
                bail!(
                    "--native-inference-activation {}: {error}",
                    activation_path.display()
                );
            }
        }
    }

    let mempool = Arc::new(Mempool::new(10_000_000));

    let native_runtime_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut native_runtime_handle: Option<arc_node::native_inference::NativeRuntimeHandle> = None;
    let mut native_vote_relay: Option<Arc<arc_node::native_inference::NativeFinalizeSink>> = None;
    let mut native_serving: Option<Arc<arc_node::native_inference::NativeServing>> = None;
    if cli.native_row_workers.is_some() && !cli.native_inference_runtime {
        anyhow::bail!(
            "--native-row-workers places the canonical executor's work on this operator's \
             machines; it needs --native-inference-runtime with a qualified artifact"
        );
    }
    if cli.native_inference_runtime {
        use arc_node::native_inference as ni;
        let context = state.native_inference_context().ok_or_else(|| {
            anyhow::anyhow!(
                "--native-inference-runtime requires an activated contract; \
                 --native-inference-activation did not produce one"
            )
        })?;
        let commitment = context
            .commitment()
            .map_err(|e| anyhow::anyhow!("activated context has no valid commitment: {e}"))?;
        let allowed =
            context.allowed_executions.first().copied().ok_or_else(|| {
                anyhow::anyhow!("activated context has an empty execution allowlist")
            })?;
        let shared_sink = Arc::new(ni::NativeFinalizeSink::new(
            state.clone(),
            mempool.clone(),
            Arc::new(validator_keypair.clone()),
        ));
        native_vote_relay = Some(shared_sink.clone());
        let native_parts = || -> anyhow::Result<(
            Arc<ni::KeyPairVoteSigner>,
            Arc<ni::NativeFinalizeSink>,
            ni::DecisionStore,
        )> {
            let store = ni::DecisionStore::open(
                std::path::Path::new(&cli.data_dir).join("native-decisions"),
                validator_keypair.address(),
                context.domain.chain_genesis,
                commitment,
            )
            .map_err(|e| anyhow::anyhow!("native decision store: {e}"))?;
            let signer = Arc::new(ni::KeyPairVoteSigner::new(validator_keypair.clone()));
            Ok((signer, shared_sink.clone(), store))
        };
        #[cfg(feature = "native-test-executor")]
        let test_identity = ni::CanonicalI8Qualification {
            artifact_hash: allowed.model_hash,
            profile_hash: allowed.profile_hash,
            generation_hash: allowed.generation_hash,
            reference_generation_qualified: false,
        };

        #[cfg(feature = "native-test-executor")]
        let started = if cli.native_inference_test_executor {
            if cli.native_row_workers.is_some() {
                anyhow::bail!(
                    "--native-row-workers needs the canonical executor, not the deterministic \
                     test executor"
                );
            }
            tracing::warn!(
                "native worker running with the DETERMINISTIC TEST EXECUTOR. No model is \
                 loaded. This is integration coverage and qualifies nothing."
            );
            let (signer, sink, store) = native_parts()?;
            let executor = Arc::new(ni::DeterministicTestExecutor::new(test_identity));
            native_serving = Some(Arc::new(ni::NativeServing::deterministic_test()));
            let runtime =
                ni::NativeWorkerRuntime::from_active(state.clone(), executor, signer, sink, store)
                    .map_err(|e| anyhow::anyhow!("native worker runtime: {e}"))?;
            Some(ni::spawn_native_runtime_with_admission(
                runtime,
                ni::NativeRuntimeBounds::default(),
                native_runtime_cancel.clone(),
                native_request_admission.clone(),
            ))
        } else {
            None
        };
        #[cfg(not(feature = "native-test-executor"))]
        let started: Option<ni::NativeRuntimeHandle> = None;

        native_runtime_handle = match started {
            Some(handle) => Some(handle),
            None => {
                let decision = ni::resolve_real_execution_decision(
                    cli.native_inference_qualification.as_deref(),
                    &allowed,
                )
                .map_err(|e| anyhow::anyhow!("real-model execution refused: {e}"))?;
                let qualification = decision.qualification;
                let row_config = cli
                    .native_row_workers
                    .as_ref()
                    .map(|path| arc_node::row_cohort::RowCohortConfig::load(path))
                    .transpose()
                    .map_err(|e| anyhow::anyhow!("--native-row-workers: {e}"))?;
                let assignment =
                    ni::runtime_assignment_hash(row_config.as_ref(), cli.native_low_residency)
                        .map_err(|e| anyhow::anyhow!("native assignment policy refused: {e}"))?;
                anyhow::ensure!(
                    context.allowed_executions.iter().any(|entry| {
                        entry.model_hash == qualification.artifact_hash
                            && entry.profile_hash == qualification.profile_hash
                            && entry.generation_hash == qualification.generation_hash
                            && entry.assignment_hash == assignment
                    }),
                    "actual native runtime assignment policy {} is not in the activated execution \
                     allowlist; refusing before model load. Existing assignment hashes are not \
                     reinterpreted or automatically approved",
                    assignment.to_hex()
                );
                let artifact = cli.native_inference_artifact.as_ref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "--native-inference-runtime needs --native-inference-artifact \
                         (the qualified canonical-I8 GGUF)"
                    )
                })?;
                let package_manifest = cli.native_package_manifest.as_ref().ok_or_else(|| {
                    anyhow::anyhow!(
                        "real-model execution needs --native-package-manifest: the approved \
                         package manifest whose hash the qualification record pins"
                    )
                })?;
                tracing::warn!(
                    "real-model execution starting under an explicit reference-qualification \
                     record. That record is an operator decision, not proof of model quality."
                );
                let loaded = if cli.native_low_residency {
                    ni::CanonicalI8NativeExecutor::load_qualified_low_residency(
                        artifact,
                        qualification,
                    )
                } else {
                    ni::CanonicalI8NativeExecutor::load_qualified(artifact, qualification)
                };
                let executor = loaded
                    .map(|executor| executor.with_kv_budget(cli.native_kv_budget_bytes))
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "native executor refused the artifact at {}: {e}. \
                                 Production execution stays gated on artifact hash, the exact \
                                 versioned profile/generation commitments, and reference \
                                 qualification.",
                            artifact.display()
                        )
                    })?;
                if executor.max_positions() < ni::MIN_NATIVE_KV_POSITIONS {
                    anyhow::bail!(
                        "--native-kv-budget-bytes {} holds {} KV positions of this model; the \
                         smallest native job needs {} (1 BOS + 1 prompt token + 1 generated \
                         token, allocated as the next power of two)",
                        cli.native_kv_budget_bytes,
                        executor.max_positions(),
                        ni::MIN_NATIVE_KV_POSITIONS
                    );
                }
                let tokenizer = artifact
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("native artifact path is not UTF-8"))
                    .and_then(|path| {
                        arc_inference::llama_spm_tokenizer::LlamaGgufSpmTokenizer::from_gguf(path)
                            .map_err(|e| anyhow::anyhow!("native artifact tokenizer: {e}"))
                    })?;
                executor
                    .verify_package(
                        artifact,
                        &tokenizer,
                        package_manifest,
                        decision.package_manifest_hash,
                    )
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "native executor refused the package: {e}. A node executes only the \
                             package its qualification record approved."
                        )
                    })?;
                tracing::info!(
                    manifest = %decision.package_manifest_hash,
                    "native package manifest verified against the loaded artifact"
                );
                let executor = match row_config {
                    Some(config) => {
                        let executor = executor
                            .connect_row_cohort(config, validator_keypair.address(), state.height())
                            .map_err(|e| anyhow::anyhow!("--native-row-workers: {e}"))?;
                        tracing::warn!(
                            "native requests may be placed on this operator's own row machines \
                             (S10, the multi-machine comparison, is not yet passed)"
                        );
                        executor
                    }
                    None => executor,
                };
                let row_cohort = executor.row_cohort();
                let executor = Arc::new(executor);
                native_serving = Some(Arc::new(
                    ni::NativeServing::canonical(Some(tokenizer), Some(executor.max_positions()))
                        .with_row_cohort(row_cohort),
                ));
                let (signer, sink, store) = native_parts()?;
                let runtime = ni::NativeWorkerRuntime::from_active(
                    state.clone(),
                    executor,
                    signer,
                    sink,
                    store,
                )
                .map_err(|e| anyhow::anyhow!("native worker runtime: {e}"))?;
                Some(ni::spawn_native_runtime_with_admission(
                    runtime,
                    ni::NativeRuntimeBounds::default(),
                    native_runtime_cancel.clone(),
                    native_request_admission.clone(),
                ))
            }
        };
        tracing::warn!("PRIVATE protocol-4 native worker runtime STARTED (bounded, cancellable)");
    }

    let mut held_ranges: Vec<(usize, usize)> = Vec::new();
    for raw in &cli.shard_ranges {
        let (s, e) = raw
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("--shard-range must be START:END, got {raw:?}"))?;
        let start: usize = s.trim().parse().map_err(|_| {
            anyhow::anyhow!("--shard-range START must be a non-negative integer, got {s:?}")
        })?;
        let end: usize = e.trim().parse().map_err(|_| {
            anyhow::anyhow!("--shard-range END must be a non-negative integer, got {e:?}")
        })?;
        if start >= end {
            return Err(anyhow::anyhow!(
                "--shard-range START ({start}) must be strictly less than END ({end})"
            ));
        }
        held_ranges.push((start, end));
    }
    if held_ranges.is_empty()
        && let (Some(start), Some(end)) = (cli.shard_start, cli.shard_end)
    {
        held_ranges.push((start, end));
    }
    held_ranges.sort();
    for i in 1..held_ranges.len() {
        if held_ranges[i].0 < held_ranges[i - 1].1 {
            return Err(anyhow::anyhow!(
                "--shard-range entries overlap: [{}, {}) and [{}, {})",
                held_ranges[i - 1].0,
                held_ranges[i - 1].1,
                held_ranges[i].0,
                held_ranges[i].1
            ));
        }
    }

    let is_shard_holder = !held_ranges.is_empty();
    let community_verify_profiles =
        rpc::CommunityVerifyProfiles::parse(&cli.community_verify_profiles)
            .map_err(|error| anyhow::anyhow!("--community-verify-profiles: {error}"))?;
    ensure!(
        !(is_shard_holder && cli.enable_i16),
        "--enable-i16 is local/nonreward-only and cannot be combined with validator shard ranges; protocol-v3 shard execution is pinned to canonical per-row INT8"
    );
    if complete_startup_shutdown_if_requested(
        &shutdown_requested,
        Some(state.as_ref()),
        &desktop_shutdown_receipt,
    )? {
        return Ok(());
    }
    let mut worker_attestation_nonce_store = match open_whole_worker_attestation_nonce_store(
        Path::new(&data_dir),
        validator_address,
        cli.full_integer_worker,
    ) {
        Ok(store) => store,
        Err(error) => {
            return Err(abort_early_startup_with_error(
                error,
                None,
                None,
                state.as_ref(),
                &native_request_admission,
                &shutdown_tx,
                &background_admission_shutdown_tx,
                &runtime_shutdown_tx,
                &mut runtime_tasks,
                arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
            )
            .await);
        }
    };
    let mut early_boot_time = None::<Instant>;
    let mut startup_rpc_server = if let Some(early_role) = early_worker_role {
        let started_at = Instant::now();
        let server = arc_node::worker_startup::StartupRpcServer::start_tcp(
            &rpc_addr,
            arc_node::worker_startup::StartupLoadingState {
                role: early_role,
                state: state.clone(),
                boot_time: started_at,
                transport_wire_policy: transport_wire_policy.clone(),
            },
        )
        .with_context(|| {
            format!("failed to start early worker loading RPC listener on {rpc_addr}")
        })?;
        tracing::info!(
            role = early_role.label(),
            address = %server.local_addr(),
            "Early worker startup RPC listening in loading state before canonical model preparation"
        );
        early_boot_time = Some(started_at);
        Some(server)
    } else {
        None
    };

    let (candle_engine, candle_model_id): (
        Option<Arc<arc_inference::candle_backend::GgufEngine>>,
        Option<arc_crypto::Hash256>,
    ) = if is_shard_holder || cli.full_integer_worker || cli.community_shard_worker {
        if cli.community_shard_worker {
            tracing::info!(
                "Integrated community shard-worker mode - candle backend and full model loading SKIPPED; partial weights load on lease acquisition"
            );
        } else if cli.full_integer_worker {
            tracing::info!(
                "Full integer community-worker mode - candle backend SKIPPED; validator shard advertisement remains disabled"
            );
        } else {
            tracing::info!("Shard holder mode - candle backend SKIPPED to save ~4 GB RAM");
        }
        (None, None)
    } else if let Some(model_path) = &cli.model {
        if !model_path.ends_with(".arc-int8") {
            let engine = Arc::new(arc_inference::candle_backend::GgufEngine::new(120_000));
            let artifact = model_artifact
                .as_ref()
                .expect("--model commitment established before model loading");
            match engine.load_gguf_artifact(artifact) {
                Ok(mid) => {
                    tracing::info!("Candle float inference ENABLED (Q4 GGUF)");
                    (Some(engine), Some(mid))
                }
                Err(e) => {
                    tracing::warn!("Candle backend failed: {} - falling back to INT8", e);
                    (None, None)
                }
            }
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };

    let inference_model: Option<Arc<arc_inference::cached_integer_model::CachedIntegerModel>> = if matches!(
        early_worker_role,
        Some(arc_node::worker_startup::EarlyWorkerStartupRole::FullIntegerWorker)
    ) {
        let model_path = cli
            .model
            .clone()
            .expect("--full-integer-worker requires --model");
        tracing::info!("Loading model from {}...", model_path);
        let load_start = Instant::now();
        match arc_node::worker_startup::run_cancellable_blocking_preparation(
            Arc::clone(&shutdown_requested),
            "full integer worker model preparation",
            move |cancel| prepare_full_integer_worker_model_blocking(&model_path, cancel.as_ref()),
            FullWorkerModelLoadError::is_cancelled,
        )
        .await
        {
            Ok(arc_node::worker_startup::StartupPreparationOutcome::Ready((artifact, model))) => {
                log_full_integer_worker_model_loaded(&model, load_start.elapsed());
                model_artifact = Some(artifact);
                model_artifact_id = model_artifact.as_ref().map(|item| item.model_id());
                Some(Arc::new(model))
            }
            Ok(arc_node::worker_startup::StartupPreparationOutcome::Cancelled) => {
                let _ = complete_early_startup_cancellation(
                    startup_rpc_server.take(),
                    state.as_ref(),
                    &native_request_admission,
                    &shutdown_requested,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                    &runtime_shutdown_tx,
                    &mut runtime_tasks,
                    &desktop_shutdown_receipt,
                    arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
                )
                .await?;
                return Ok(());
            }
            Err(error) => {
                return Err(abort_early_startup_with_error(
                    error,
                    startup_rpc_server.take(),
                    None,
                    state.as_ref(),
                    &native_request_admission,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                    &runtime_shutdown_tx,
                    &mut runtime_tasks,
                    arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
                )
                .await);
            }
        }
    } else if cli.community_shard_worker {
        None
    } else if let Some(model_path) = &cli.model {
        tracing::info!("Loading model from {}...", model_path);
        let load_start = Instant::now();
        let load_result = if cli.tokenizer_only || candle_engine.is_some() {
            tracing::info!("TOKENIZER-ONLY MODE: loading vocab + config, no weights (~30MB)");
            arc_inference::cached_integer_model::load_tokenizer_only(model_path)
        } else if model_path.ends_with(".arc-int8") {
            arc_inference::cached_integer_model::load_cached_model_binary(model_path)
        } else if !held_ranges.is_empty() {
            let summary: Vec<String> = held_ranges
                .iter()
                .map(|(s, e)| format!("[{s}, {e})"))
                .collect();
            tracing::info!("SHARD MODE: loading ranges {}", summary.join(", "));
            arc_inference::cached_integer_model::load_cached_model_ranges(model_path, &held_ranges)
        } else if cli.full_integer_worker {
            arc_inference::cached_integer_model::load_cached_model_canonical_i8(model_path)
        } else {
            arc_inference::cached_integer_model::load_cached_model(model_path)
        };
        match load_result {
            Ok(mut model) => {
                if cli.full_integer_worker {
                    model.enforce_canonical_i8_profile();
                    tracing::info!(
                        profile =
                            arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE,
                        "Pinned full community worker to the validator-compatible reward profile"
                    );
                }
                if is_shard_holder {
                    model.enforce_canonical_i8_profile();
                    tracing::info!(
                        profile =
                            arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE,
                        "Pinned protocol-v3 shard holder to the canonical reward verification profile"
                    );
                }
                let elapsed = load_start.elapsed();
                let mb_held: usize = model
                    .layers
                    .iter()
                    .filter(|l| l.is_loaded())
                    .map(|l| {
                        l.wq.memory_bytes()
                            + l.wk.memory_bytes()
                            + l.wv.memory_bytes()
                            + l.wo.memory_bytes()
                            + l.w_gate.memory_bytes()
                            + l.w_up.memory_bytes()
                            + l.w_down.memory_bytes()
                    })
                    .sum::<usize>()
                    / (1024 * 1024);
                let layers_held = model.layers.iter().filter(|l| l.is_loaded()).count();
                let want_i16 = !is_shard_holder
                    && !cli.full_integer_worker
                    && (cli.enable_i16 || cfg!(target_arch = "aarch64"));
                if model.i16_layers.is_none() && layers_held > 0 && want_i16 {
                    model.enable_i16();
                    tracing::info!(
                        "I16 dispatch enabled (promoted from I8); engine label will report \"INT16 integer\""
                    );
                } else if model.i16_layers.is_none() && layers_held > 0 {
                    tracing::info!(
                        "I16 promotion SKIPPED on {}: from_i8 adds no precision and this \
                             target's i16 dot product is scalar, so promoting would double \
                             per-layer weight bytes for identical output. Pass --enable-i16 to force.",
                        std::env::consts::ARCH
                    );
                }
                let kernels = arc_inference::canonical_simd::kernel_report();
                if model.has_canonical_i8_profile() {
                    tracing::info!(
                        one_token = kernels.one_token_label(),
                        batched = kernels.batched_label(),
                        pin_status = kernels.pin_status.label(),
                        "Canonical INT8 projection kernels: {kernels}"
                    );
                } else {
                    tracing::info!(
                        "Canonical INT8 projection kernels: {kernels}. This model is not on \
                             the canonical per-row INT8 profile, so none of its projections run them"
                    );
                }
                tracing::info!(
                    "Model loaded in {:.1}s - {} layers held / {} total, {} MB shard weights, vocab {}",
                    elapsed.as_secs_f64(),
                    layers_held,
                    model.config.n_layers,
                    mb_held,
                    model.config.vocab_size
                );
                tracing::info!(
                    kernel = arc_inference::canonical_simd::effective_kernel_name(),
                    source = arc_inference::canonical_simd::kernel_choice_source(),
                    "Canonical INT8 projection kernel selected \
                         (ARC_CANONICAL_KERNEL=scalar forces the scalar reference)"
                );
                Some(Arc::new(model))
            }
            Err(e) => {
                tracing::error!("Failed to load model: {}", e);
                None
            }
        }
    } else {
        None
    };

    if !matches!(
        early_worker_role,
        Some(arc_node::worker_startup::EarlyWorkerStartupRole::FullIntegerWorker)
    ) && let Some(artifact) = &model_artifact
    {
        artifact
            .verify_unchanged()
            .context("--model changed while the inference runtime was loading it")?;
    }
    if cli.full_integer_worker {
        let model = inference_model.as_ref().ok_or_else(|| {
            anyhow::anyhow!("--full-integer-worker failed to load the deterministic integer model")
        })?;
        ensure!(
            model.has_all_transformer_layers(),
            "--full-integer-worker loaded only {}/{} transformer layers",
            model
                .layers
                .iter()
                .filter(|layer| layer.is_loaded())
                .count(),
            model.config.n_layers
        );
        ensure!(
            candle_engine.is_none() && held_ranges.is_empty() && model.has_canonical_i8_profile(),
            "--full-integer-worker invariant failed: worker must use the canonical per-row INT8 profile and must not advertise shard ranges"
        );
    }
    let prepared_shard_worker = if let Some((spec, validated)) = integrated_shard_launch.take() {
        let prepared = match arc_node::worker_startup::run_cancellable_blocking_preparation(
            Arc::clone(&shutdown_requested),
            "integrated community shard worker preparation",
            move |cancel| {
                community_shard_cli::prepare_launch_spec_blocking(
                    &spec,
                    &validated,
                    cancel.as_ref(),
                )
            },
            |error| {
                error
                    .downcast_ref::<community_shard_cli::ModelPreparationCanceled>()
                    .is_some()
            },
        )
        .await
        {
            Ok(arc_node::worker_startup::StartupPreparationOutcome::Ready(prepared)) => prepared,
            Ok(arc_node::worker_startup::StartupPreparationOutcome::Cancelled) => {
                let _ = complete_early_startup_cancellation(
                    startup_rpc_server.take(),
                    state.as_ref(),
                    &native_request_admission,
                    &shutdown_requested,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                    &runtime_shutdown_tx,
                    &mut runtime_tasks,
                    &desktop_shutdown_receipt,
                    arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
                )
                .await?;
                return Ok(());
            }
            Err(error) => {
                return Err(abort_early_startup_with_error(
                    error,
                    startup_rpc_server.take(),
                    None,
                    state.as_ref(),
                    &native_request_admission,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                    &runtime_shutdown_tx,
                    &mut runtime_tasks,
                    arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
                )
                .await);
            }
        };
        ensure!(
            candle_engine.is_none() && inference_model.is_none() && held_ranges.is_empty(),
            "--community-shard-worker invariant failed: candle backend, full integer model, and validator shard ranges must remain unloaded"
        );
        tracing::info!(
            coordinator_url = %prepared.report.coordinator_url,
            coordinator_id = %prepared.report.coordinator_id,
            transaction_domain = %prepared.report.transaction_domain,
            model_id = %prepared.report.model_id,
            model_name = %prepared.report.model_name,
            admitted_max_resident_layers = prepared.report.admission.admitted_max_resident_layers,
            max_working_set_bytes = prepared.report.max_working_set_bytes,
            threads = prepared.report.threads,
            "Prepared integrated community shard worker (no tensor weights loaded at startup)"
        );
        Some(prepared)
    } else {
        None
    };
    if shutdown_requested.load(std::sync::atomic::Ordering::SeqCst)
        && complete_early_startup_cancellation(
            startup_rpc_server.take(),
            state.as_ref(),
            &native_request_admission,
            &shutdown_requested,
            &shutdown_tx,
            &background_admission_shutdown_tx,
            &runtime_shutdown_tx,
            &mut runtime_tasks,
            &desktop_shutdown_receipt,
            arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
        )
        .await?
    {
        return Ok(());
    }

    let (community_mode, community_networking) =
        resolve_community_networking(&cli, stake, &community_rpc_bases);
    let worker_model = if community_networking {
        resolve_community_worker_model(inference_model.as_deref(), model_artifact_id)
    } else {
        None
    };
    if worker_attestation_nonce_store.is_none() {
        worker_attestation_nonce_store = match open_whole_worker_attestation_nonce_store(
            Path::new(&data_dir),
            validator_address,
            whole_model_community_worker_active(community_networking, worker_model.is_some()),
        ) {
            Ok(store) => store,
            Err(error) => {
                return Err(abort_early_startup_with_error(
                    error,
                    startup_rpc_server.take(),
                    None,
                    state.as_ref(),
                    &native_request_admission,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                    &runtime_shutdown_tx,
                    &mut runtime_tasks,
                    arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
                )
                .await);
            }
        };
    }
    let whole_worker_fatal_error: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));

    let boot_time = early_boot_time.unwrap_or_else(Instant::now);

    let mut consensus_thread = None::<std::thread::JoinHandle<()>>;

    let (inbound_tx, inbound_rx) = mpsc::channel::<InboundMessage>(1000);
    let (outbound_tx, outbound_rx) = mpsc::channel::<OutboundMessage>(4000);
    let peer_count = Arc::new(AtomicU32::new(0));

    #[cfg(feature = "benchmark-tools")]
    let benchmark_pool = if benchmark_mode {
        state.start_benchmark_indexer();
        let pool = BenchmarkPool::start(
            bench_sender_start,
            bench_sender_count,
            bench_sign_threads,
            10_000,
        );
        tracing::info!(
            "Benchmark mode ACTIVE - ed25519 signed txs, senders {}-{}, async indexing",
            bench_sender_start,
            bench_sender_start + bench_sender_count - 1
        );
        Some(Arc::new(pool))
    } else {
        None
    };
    #[cfg(not(feature = "benchmark-tools"))]
    let benchmark_pool: Option<Arc<BenchmarkPool>> = None;

    let peer_vals: Vec<(Hash256, u64)> = genesis_validators
        .iter()
        .filter(|(addr, _)| *addr != validator_address)
        .cloned()
        .collect();
    let runtime_roles = node_runtime_roles(
        chain_participation_enabled,
        state.active_protocol_version().major,
    );
    let all_vals: Vec<(Hash256, u64)> = if runtime_roles.chain_participation {
        let mut v = vec![(validator_address, stake)];
        v.extend(&peer_vals);
        v
    } else {
        Vec::new()
    };
    let dag_validators = Arc::new(parking_lot::RwLock::new(all_vals));
    let dag_round = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let dag_committed = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut rpc_consensus_engine: Option<Arc<arc_consensus::ConsensusEngine>> = None;

    if runtime_roles.chain_participation {
        let recovery_dag_startup = prepare_recovery_dag_startup(Path::new(&data_dir), &state)?;
        let mut consensus = ConsensusManager::new_with_keypair(
            validator_address,
            stake,
            4,
            benchmark_mode,
            &peer_vals,
            validator_keypair.clone(),
        );
        consensus.signing_record_path =
            Some(Path::new(&data_dir).join("consensus-signing-record.bin"));
        if let Some(rounds) = cli.dag_retained_rounds {
            consensus.engine.set_retained_rounds(rounds);
        }
        if let Some(blocks) = cli.snapshot_every_blocks {
            consensus.snapshot_every_blocks = blocks;
        }
        consensus.native_vote_relay = native_vote_relay.clone();
        consensus.native_request_admission = native_request_admission.clone();
        if consensus.snapshot_every_blocks == 0 {
            tracing::warn!(
                "State snapshots are DISABLED; every restart replays the entire WAL, and that \
                 cost grows with the chain"
            );
        } else {
            tracing::info!(
                every_blocks = consensus.snapshot_every_blocks,
                "State snapshot interval: the upper bound on WAL records a restart must apply"
            );
        }
        tracing::info!(
            retained_rounds = consensus.engine.retained_rounds(),
            "DAG retention: how far behind a validator may fall and still rejoin \
             by history transfer"
        );
        consensus.require_full_committee_at_genesis = cli.require_full_committee_at_genesis;
        if consensus.require_full_committee_at_genesis {
            tracing::warn!(
                "DEVELOPMENT START BARRIER: round-0 proposals wait for the FULL genesis \
                 committee, not a quorum. This is stricter than the protocol requires and is \
                 intended for local multi-node experiments."
            );
        }
        if let Some(context) = state.recovery_context() {
            let domain = arc_consensus::ConsensusDomain::new(
                context.domain_hash(),
                context.recovery_epoch,
                context.validator_set_id,
            );
            if let Some(startup) = recovery_dag_startup.as_ref() {
                ensure!(
                    startup.binding.consensus_domain == domain,
                    "recovery DAG binding differs from the active consensus domain"
                );
            }
            install_startup_consensus_domains(&consensus.engine, genesis_hash, Some(domain))
                .map_err(|error| {
                    anyhow::anyhow!("failed to install recovery consensus domain: {error}")
                })?;
        } else {
            install_startup_consensus_domains(&consensus.engine, genesis_hash, None).map_err(
                |error| anyhow::anyhow!("failed to install certificate domain: {error}"),
            )?;
        }
        consensus.dag_validators = Some(dag_validators.clone());
        consensus.dag_round = Some(dag_round.clone());
        consensus.dag_committed = Some(dag_committed.clone());
        rpc_consensus_engine = Some(consensus.engine.clone());
        if let Some(startup) = recovery_dag_startup.as_ref() {
            let (store, selected_generation) =
                initialize_recovery_generation_store(state.as_ref(), startup)?;
            let (staged_records, staged_summary) =
                stage_recovery_generation_records(&store, &selected_generation)?;
            let RecoveryDagReplay {
                current_round: recovered_round,
                next_commit_round: recovered_committed,
                transactions: recovered_transactions,
                repaired_commit,
            } = replay_recovery_dag_generation(
                consensus.engine.as_ref(),
                state.as_ref(),
                startup,
                &selected_generation,
                &staged_records,
            )?;
            consensus.install_recovered_preimages(recovered_transactions.clone());
            let mut restored_transactions = 0usize;
            for transaction in recovered_transactions {
                if state.get_receipt(&transaction.hash.0).is_none()
                    && state
                        .validate_v3_transaction_admission(&transaction)
                        .is_ok()
                {
                    mempool.insert(transaction).map_err(|error| {
                        anyhow::anyhow!(
                            "failed to restore a recovery-domain DAG transaction into the mempool: {error}"
                        )
                    })?;
                    restored_transactions += 1;
                }
            }
            dag_round.store(recovered_round, std::sync::atomic::Ordering::SeqCst);
            dag_committed.store(recovered_committed, std::sync::atomic::Ordering::SeqCst);

            let active_generation = compact_replayed_recovery_generation(
                &store,
                state.as_ref(),
                startup,
                &selected_generation,
                &staged_summary,
                consensus.engine.as_ref(),
                &staged_records,
            )?;
            let active_writer = store
                .open_current_active_writer(
                    &active_generation.manifest.binding,
                    active_generation.pin,
                )
                .context("failed to open the pinned recovery DAG active writer")?;
            consensus.recovery_dag_writer =
                Some(Arc::new(parking_lot::Mutex::new(Some(active_writer))));
            consensus.recovery_dag_rollover = Some(Arc::new(LiveRecoveryDagRollover {
                store,
                startup: startup.clone(),
                current: parking_lot::Mutex::new(active_generation.clone()),
            }));
            if let Some((hash, round)) = repaired_commit {
                tracing::warn!(
                    %hash,
                    round,
                    generation = %active_generation.pin.hash,
                    "Bound the repaired state/DAG commit crash window into a new generation baseline"
                );
            }
            tracing::info!(
                recovered_round,
                recovered_committed,
                manifest_hash = %startup.binding.manifest_hash,
                validator_set_commitment = %startup.binding.validator_set_commitment,
                generation = %active_generation.pin.hash,
                archived_legacy_wal = ?startup.archived_legacy_wal,
                restored_transactions,
                "Recovery DAG cursor and bounded writer are pinned to the signed ARCCHKPT domain"
            );
        } else {
            let dag_wal_path = Path::new(&data_dir).join("dag-wal");
            let dag_wal_round = restore_legacy_dag_wal_and_read_round(&dag_wal_path)?;
            let rebase_cursor = state
                .rebase_anchor_round()
                .map(|round| round.saturating_add(1))
                .unwrap_or(0);
            let recovered_round = dag_wal_round.max(rebase_cursor);
            if recovered_round > 0 {
                let recovered_committed = {
                    let record = consensus.load_signing_record();
                    let next = record.next_round_to_scan();
                    tracing::info!(
                        last_applied = ?record.last_applied_round,
                        next_round_to_scan = next,
                        "Local commit record read"
                    );
                    next.max(rebase_cursor).min(recovered_round)
                };
                consensus
                    .engine
                    .restore_round_from_local_wal(recovered_round, recovered_committed);

                tracing::info!(
                    recovered_round,
                    recovered_committed,
                    "DAG WAL round restored from local disk; commit cursor restored from this node's own durable commit record"
                );
            } else {
                tracing::info!("DAG WAL is empty - starting fresh from round 0");
            }

            let dag_wal = arc_state::WalWriter::with_segments(&dag_wal_path, 64 * 1024 * 1024)
                .with_context(|| {
                    format!(
                        "legacy DAG persistence WAL is invalid or unavailable at {}",
                        dag_wal_path.display()
                    )
                })?;
            consensus.dag_wal = Some(Arc::new(dag_wal));
            tracing::info!(
                "Legacy DAG persistence WAL enabled: {}",
                dag_wal_path.display()
            );
        }

        let bootstrap_peers: Vec<SocketAddr> =
            peers.iter().filter_map(|peer| peer.parse().ok()).collect();
        let listen_ip = p2p_listen_ip(p2p_port, benchmark_mode, cli.insecure_dev_validator_seed);
        let listen_addr = SocketAddr::from((listen_ip, p2p_port));
        let mut allowed_validator_addresses = std::collections::HashSet::new();
        allowed_validator_addresses.insert(validator_address.0);
        allowed_validator_addresses.extend(genesis_validators.iter().map(|(address, _)| address.0));
        let (startup_tx, startup_rx) = tokio::sync::oneshot::channel();
        let transport_shutdown = runtime_shutdown_rx.clone();
        let transport_task = tokio::spawn(run_transport_with_readiness_and_shutdown(
            listen_addr,
            bootstrap_peers,
            validator_address,
            stake,
            genesis_hash,
            Arc::new(allowed_validator_addresses),
            outbound_rx,
            inbound_tx,
            peer_count.clone(),
            validator_keypair.clone(),
            data_dir.clone(),
            startup_tx,
            transport_shutdown,
            transport_wire_policy.clone(),
        ));
        let bound_addr =
            match tokio::time::timeout(std::time::Duration::from_secs(15), startup_rx).await {
                Ok(Ok(Ok(bound_addr))) => bound_addr,
                Ok(Ok(Err(error))) => {
                    transport_task.abort();
                    bail!("authenticated validator transport failed startup: {error}");
                }
                Ok(Err(_)) => {
                    transport_task.abort();
                    bail!("authenticated validator transport exited before reporting readiness");
                }
                Err(_) => {
                    transport_task.abort();
                    bail!("authenticated validator transport readiness timed out after 15 seconds");
                }
            };
        tracing::info!(
            bound = %bound_addr,
            "Authenticated validator transport is ready before consensus startup"
        );
        let transport_exit_shutdown = runtime_shutdown_rx.clone();
        runtime_tasks.push(tokio::spawn(async move {
            match transport_task.await {
                Ok(()) if *transport_exit_shutdown.borrow() => {
                    tracing::info!("Authenticated validator transport joined for shutdown");
                    return;
                }
                Ok(()) => {
                    tracing::error!(
                        "Authenticated validator transport exited after readiness; terminating node"
                    );
                }
                Err(error) => {
                    tracing::error!(
                        error = %error,
                        "Authenticated validator transport task failed after readiness; terminating node"
                    );
                }
            }
            std::process::exit(1);
        }));

        consensus.set_proposer_mode(cli.proposer_mode);
        let state_clone = state.clone();
        let mempool_clone = mempool.clone();
        let pool_clone = benchmark_pool.clone();
        let consensus_shutdown = runtime_shutdown_rx.clone();
        let consensus_exit_shutdown = runtime_shutdown_rx.clone();
        consensus_thread = Some(
            std::thread::Builder::new()
                .name("consensus".into())
                .spawn(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .expect("consensus runtime");
                        rt.block_on(async move {
                            consensus
                                .run_consensus_loop_with_shutdown(
                                    state_clone,
                                    mempool_clone,
                                    Some(inbound_rx),
                                    Some(outbound_tx),
                                    pool_clone,
                                    consensus_shutdown,
                                )
                                .await;
                        });
                    }));
                    match result {
                        Ok(()) if *consensus_exit_shutdown.borrow() => {
                            tracing::info!("Consensus thread joined for shutdown");
                            return;
                        }
                        Ok(()) => {
                            tracing::error!("Consensus loop exited unexpectedly - shutting down");
                        }
                        Err(panic_info) => {
                            tracing::error!("CONSENSUS THREAD PANICKED: {:?}", panic_info);
                        }
                    }
                    std::process::exit(1);
                })
                .context("failed to spawn consensus thread")?,
        );
    } else {
        drop(inbound_rx);
        drop(outbound_tx);
        drop(inbound_tx);
        drop(outbound_rx);
        if migration_observer {
            tracing::warn!(
                "Chain P2P/consensus is OFF while genesis validator migration is pending; community HTTP inference remains active"
            );
        } else {
            tracing::info!(
                "Chain P2P/consensus is OFF for this stake-zero community worker; community HTTP inference remains active"
            );
        }
    }

    let eth_server_task = if eth_rpc_port > 0 {
        let eth_addr = format!("127.0.0.1:{}", eth_rpc_port);
        let mut eth_node = rpc::build_node_state(
            state.clone(),
            mempool.clone(),
            validator_address,
            Some(Arc::new(validator_keypair.clone())),
            stake,
            boot_time,
            peer_count.clone(),
            inference_model.clone(),
            candle_engine.clone(),
            candle_model_id,
            model_artifact_id,
        );
        eth_node.chain_identity = genesis_chain_identity.clone();
        tracing::info!("ETH RPC    : {} (MetaMask/Hardhat/Foundry)", eth_addr);
        let eth_shutdown = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            rpc::serve_eth(&eth_addr, eth_node, Some(eth_shutdown)).await
        }))
    } else {
        None
    };

    if candle_engine.is_some() {
        tracing::info!("Inference  : ENABLED (candle Q4 float, coherent output)");
    } else if inference_model.is_some() {
        tracing::info!("Inference  : ENABLED (INT8 integer engine)");
    }
    match &rpc_listener {
        rpc::RpcListen::Tcp(address) => tracing::info!("RPC server listening on {}", address),
        #[cfg(unix)]
        rpc::RpcListen::Unix(path) => {
            tracing::info!(
                "RPC server listening on sealed Unix socket {}",
                path.display()
            )
        }
    }

    if runtime_roles.tier1_background_inference {
        let validator_task = arc_node::inference_validator::InferenceValidatorTask::new(
            state.clone(),
            mempool.clone(),
            validator_address,
            validator_keypair.clone(),
            candle_engine.clone(),
            inference_model.clone(),
            model_artifact_id,
        )
        .with_worker_execution_gate(native_request_admission.worker_execution_gate());
        let validator_shutdown = background_admission_shutdown_rx.clone();
        runtime_tasks.push(tokio::spawn(async move {
            validator_task.run_with_shutdown(validator_shutdown).await;
        }));
        tracing::info!(
            "Tier 1 validator task spawned (candle={}, tokenizer={})",
            candle_engine.is_some(),
            inference_model.is_some()
        );
    } else if !runtime_roles.chain_participation {
        tracing::info!(
            "Tier 1 on-chain validator task skipped in genesis-migration community observer mode"
        );
    } else {
        tracing::info!(
            protocol_major = state.active_protocol_version().major,
            "Tier 1 background validator disabled while paid inference is dark for this protocol"
        );
    }

    let shard_ranges_are_loaded = inference_model.as_ref().is_some_and(|model| {
        held_ranges.iter().all(|(start, end)| {
            *end <= model.layers.len()
                && model.layers[*start..*end]
                    .iter()
                    .all(arc_inference::cached_integer_model::CachedLayer::is_loaded)
        })
    });
    if !held_ranges.is_empty() && !shard_ranges_are_loaded {
        tracing::warn!(
            "Configured shard ranges are not fully loaded; this node will not announce or serve them"
        );
    }
    let interleaved_rope_qk: Option<Arc<arc_inference::cached_integer_model::InterleavedRopeQk>> =
        match (
            &inference_model,
            community_verify_profiles.interleaved_rope(),
        ) {
            (Some(model), true) if is_shard_holder && shard_ranges_are_loaded => {
                let copy = arc_inference::cached_integer_model::InterleavedRopeQk::from_resident_layers(
                model,
            )
            .map_err(|error| {
                anyhow::anyhow!(
                    "--community-verify-profiles rope-interleaved-v1: cannot build the interleaved-RoPE Q/K copy: {error}"
                )
            })?;
                tracing::info!(
                    layers = copy.layer_count(),
                    weight_mb = copy.weight_bytes() / (1024 * 1024),
                    accounted_mb = copy.memory_bytes() / (1024 * 1024),
                    "Loaded the interleaved-RoPE Q/K copy of this node's shard layers (--community-verify-profiles)"
                );
                Some(Arc::new(copy))
            }
            _ => None,
        };
    let (shard_infos_for_broadcast, interleaved_rope_shard_infos): (
        Vec<rpc::ShardInfo>,
        Vec<rpc::ShardInfo>,
    ) = match (&held_ranges, &inference_model, model_artifact_id) {
        (ranges, Some(model), Some(artifact_id))
            if !ranges.is_empty() && shard_ranges_are_loaded =>
        {
            rpc::shard_announcements(
                model,
                ranges,
                artifact_id,
                &advertised_shard_rpc_origin(&cli, &rpc_addr)?,
                &public_node_name(&cli),
                interleaved_rope_qk.as_deref(),
            )
        }
        _ => (Vec::new(), Vec::new()),
    };
    let shard_infos = shard_infos_for_broadcast.clone();

    if !shard_infos_for_broadcast.is_empty() {
        let sis: Vec<rpc::ShardInfo> = shard_infos_for_broadcast
            .iter()
            .chain(&interleaved_rope_shard_infos)
            .cloned()
            .collect();
        let announcement_targets = coordinator_rpc_bases.clone();
        if announcement_targets.is_empty() {
            tracing::info!(
                "No remote shard announcement origin configured; local shard TTL is refreshed in-process"
            );
        } else {
            let shard_announcement_keypair = validator_keypair.clone();
            let shard_announcement_shutdown = background_admission_shutdown_rx.clone();
            runtime_tasks.push(tokio::spawn(
                run_signed_shard_announcement_loop_with_shutdown(
                    sis,
                    announcement_targets,
                    shard_announcement_keypair,
                    shard_announcement_shutdown,
                ),
            ));

            tracing::info!("Signed direct-holder shard broadcaster started (15s tick)");
        }
    }

    if cli.no_community && (cli.community_mode || stake == 0) {
        tracing::info!(
            "--no-community: observer mode. This node will NOT register, heartbeat or \
             claim work from its peers; it only reads from them."
        );
    }

    if community_mode && !community_networking {
        tracing::warn!(
            "Community mode has no coordinator RPC origin. Configure one or more explicit --community-rpc-url https://... values; P2P seeds are intentionally not converted into HTTP targets."
        );
    }

    if community_networking {
        tracing::info!("╔═══════════════════════════════════════╗");
        tracing::info!("║  COMMUNITY MODE ACTIVE                ║");
        tracing::info!("║  Registering with seed coordinators   ║");
        tracing::info!("║  Capability is verified after load    ║");
        tracing::info!("╚═══════════════════════════════════════╝");
    }

    let compute_pool = rpc::ComputePool::default();

    if community_networking {
        let worker_id = format!("0x{}", hex::encode(validator_address.0));
        let (public_worker_name, rejected_nickname) =
            community_registration_name(&worker_id, cli.node_name.as_deref());
        if let Some(reason) = rejected_nickname {
            tracing::warn!(
                public_name = %public_worker_name,
                reason,
                "--node-name is not used on public community scoreboards"
            );
        }
        tracing::info!(
            public_name = %public_worker_name,
            "community worker public name (choose a nickname with --node-name)"
        );
        let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
        if inference_model.is_some() && worker_model.is_none() {
            tracing::warn!(
                "Loaded model is partial, tokenizer-only, or non-canonical; registering as \
                 relay/observer and disabling reward-bearing community inference"
            );
        }

        let community_rpc_targets = community_rpc_bases.clone();

        let worker_id_c = worker_id.clone();
        let platform_c = platform.clone();
        let model_name_c = worker_model.as_ref().map(|(name, _, _)| name.clone());
        let model_id_c = worker_model
            .as_ref()
            .map(|(_, model_id, _)| model_id.clone());
        let execution_profile_c = worker_model.as_ref().map(|_| {
            arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE.to_string()
        });
        let community_rpc_targets_c = community_rpc_targets.clone();
        let registration_keypair = validator_keypair.clone();
        let mut registration_shutdown = Some(background_admission_shutdown_rx.clone());
        let (mut whole_worker_stop_tx, mut registration_worker_stop) = if worker_model.is_some() {
            let (tx, rx) = tokio::sync::watch::channel(false);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let worker_status = arc_node::community_worker::install(Arc::new(
            arc_node::community_worker::CommunityWorkerStatus::new(
                worker_id.clone(),
                public_worker_name.clone(),
                community_rpc_targets.len(),
                cli.prevent_sleep_during_jobs,
            ),
        ));
        let reregister = Arc::new(arc_node::community_worker::ReregistrationQueue::new());
        let registration_status = worker_status.clone();
        let registration_wakeup = reregister.clone();

        runtime_tasks.push(tokio::spawn(async move {
            if sleep_or_any_runtime_shutdown(
                &mut registration_shutdown,
                &mut registration_worker_stop,
                std::time::Duration::from_secs(5),
            )
            .await
            {
                if registration_worker_stop
                    .as_ref()
                    .is_some_and(|receiver| *receiver.borrow())
                {
                    registration_status.record_registration_round(0);
                    registration_status
                        .set_state(arc_node::community_worker::WorkerState::Reconnecting);
                }
                return;
            }
            let client = match reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .build()
            {
                Ok(c) => c,
                Err(_) => return,
            };

            let capabilities: Vec<String> = if model_name_c.is_some() && model_id_c.is_some() {
                vec!["inference".to_string()]
            } else {
                vec!["relay".to_string()]
            };
            let register_payload = rpc::CommunityRegisterRequest {
                worker_id: worker_id_c.clone(),
                name: public_worker_name,
                capabilities,
                model: model_name_c,
                model_id: model_id_c,
                execution_profile: execution_profile_c,
                platform: platform_c,
            };
            let heartbeat_payload = rpc::CommunityHeartbeatRequest {
                worker_id: worker_id_c,
                work_completed: None,
            };

            enum Round {
                Scheduled,
                Requested(Vec<String>),
            }
            let mut ticks: u64 = 0;
            let mut round = Round::Scheduled;
            let mut next_scheduled = tokio::time::Instant::now();
            let mut previous_round = std::time::SystemTime::now();
            loop {
                if registration_worker_stop
                    .as_ref()
                    .is_some_and(|receiver| *receiver.borrow())
                {
                    registration_status.record_registration_round(0);
                    registration_status
                        .set_state(arc_node::community_worker::WorkerState::Reconnecting);
                    return;
                }
                let now = std::time::SystemTime::now();
                let woke_from_sleep = arc_node::community_worker::wall_clock_gap_suggests_sleep(
                    previous_round,
                    now,
                    COMMUNITY_PRESENCE_INTERVAL,
                );
                previous_round = now;
                if woke_from_sleep {
                    tracing::info!(
                        "wall clock jumped (sleep or suspend); registering again with every coordinator"
                    );
                }
                let (targets, register_tick, scheduled) =
                    match std::mem::replace(&mut round, Round::Scheduled) {
                        Round::Requested(requested)
                            if !requested.is_empty() && !woke_from_sleep =>
                        {
                            tracing::info!(
                                coordinators = ?requested,
                                "registering again with coordinators that no longer know this worker"
                            );
                            (requested, true, false)
                        }
                        _ => (
                            community_rpc_targets_c.clone(),
                            ticks.is_multiple_of(4) || woke_from_sleep,
                            true,
                        ),
                    };
                let mut set = tokio::task::JoinSet::new();
                for addr in &targets {
                    let client = client.clone();
                    let addr = addr.clone();
                    let register_payload = register_payload.clone();
                    let heartbeat_payload = heartbeat_payload.clone();
                    let keypair = registration_keypair.clone();
                    set.spawn(async move {
                        let mut response = if register_tick {
                            post_signed_community(
                                &client,
                                &addr,
                                rpc::COMMUNITY_REGISTER_PATH,
                                register_payload.clone(),
                                &keypair,
                                std::time::Duration::from_secs(5),
                            )
                            .await
                        } else {
                            post_signed_community(
                                &client,
                                &addr,
                                rpc::COMMUNITY_HEARTBEAT_PATH,
                                heartbeat_payload,
                                &keypair,
                                std::time::Duration::from_secs(5),
                            )
                            .await
                        };
                        if !register_tick
                            && response.as_ref().is_ok_and(|response| {
                                response.status() == reqwest::StatusCode::NOT_FOUND
                            })
                        {
                            tracing::info!(
                                seed = %addr,
                                "coordinator no longer knows this worker; registering again"
                            );
                            response = post_signed_community(
                                &client,
                                &addr,
                                rpc::COMMUNITY_REGISTER_PATH,
                                register_payload,
                                &keypair,
                                std::time::Duration::from_secs(5),
                            )
                            .await;
                        }
                        match response {
                            Ok(response) if response.status().is_success() => true,
                            Ok(response) => {
                                tracing::warn!(
                                    seed = %addr,
                                    status = %response.status(),
                                    "coordinator rejected authenticated community presence"
                                );
                                false
                            }
                            Err(error) => {
                                tracing::debug!(seed = %addr, %error, "community presence POST failed");
                                false
                            }
                        }
                    });
                }
                let mut accepted = 0usize;
                while let Some(result) = set.join_next().await {
                    if matches!(result, Ok(true)) {
                        accepted += 1;
                    }
                }
                if scheduled {
                    registration_status.record_registration_round(accepted);
                    ticks += 1;
                    next_scheduled = tokio::time::Instant::now() + COMMUNITY_PRESENCE_INTERVAL;
                }
                tokio::select! {
                    biased;
                    () = wait_for_optional_runtime_shutdown(&mut registration_shutdown) => return,
                    () = wait_for_optional_runtime_shutdown(&mut registration_worker_stop) => {
                        registration_status.record_registration_round(0);
                        registration_status
                            .set_state(arc_node::community_worker::WorkerState::Reconnecting);
                        tracing::warn!(
                            "Stopping community inference presence registration after fatal local attestation nonce failure"
                        );
                        return;
                    }
                    () = registration_wakeup.notified() => {
                        round = Round::Requested(registration_wakeup.take_pending());
                    }
                    () = tokio::time::sleep_until(next_scheduled) => round = Round::Scheduled,
                }
            }
        }));
        tracing::info!(
            "Community-mode HTTP registration started (worker_id={})",
            worker_id
        );

        if cli.community_region_probe && worker_model.is_some() {
            runtime_tasks.push(tokio::spawn(run_community_region_probe_loop(
                community_rpc_targets.clone(),
                validator_keypair.clone(),
                worker_id.clone(),
                Some(background_admission_shutdown_rx.clone()),
            )));
        }

        if let (
            Some(model),
            Some((_, worker_model_id, worker_model_id_hash)),
            Some(attestation_nonce_store),
            Some(whole_worker_stop_tx),
        ) = (
            inference_model.clone(),
            worker_model.clone(),
            worker_attestation_nonce_store.take(),
            whole_worker_stop_tx.take(),
        ) {
            if community_worker_batched_prefill_default(
                stake,
                std::env::var("ARC_BATCHED_PREFILL").ok().as_deref(),
            ) {
                arc_inference::canonical_prefill::set_batched_prefill_enabled(true);
            }
            let worker_id_w = worker_id.clone();
            let community_rpc_targets_w = community_rpc_targets.clone();
            let worker_keypair = validator_keypair.clone();
            let worker_address = validator_address;
            let mut attestation_nonce_store = Some(attestation_nonce_store);
            let failure_control = WholeWorkerFailureControl {
                status: worker_status.clone(),
                whole_worker_stop_tx,
                chain_participation: runtime_roles.chain_participation,
                background_admission_shutdown_tx: background_admission_shutdown_tx.clone(),
                shutdown_tx: shutdown_tx.clone(),
                fatal_error: whole_worker_fatal_error.clone(),
            };
            let worker_execution_gate = native_request_admission.worker_execution_gate();
            let mut worker_shutdown = Some(background_admission_shutdown_rx.clone());
            let status_w = worker_status.clone();
            let reregister_w = reregister.clone();
            let prevent_sleep_during_jobs = cli.prevent_sleep_during_jobs;
            let compute_pool_w = compute_pool.clone();

            runtime_tasks.push(tokio::spawn(async move {
                use arc_node::community_worker::{JobOutcome, KeepAwake, WorkerState};

                if sleep_or_runtime_shutdown(
                    &mut worker_shutdown,
                    std::time::Duration::from_secs(10),
                )
                .await
                {
                    return;
                }
                let client = match reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(35))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                {
                    Ok(c) => c,
                    Err(_) => return,
                };
                tracing::info!(
                    address = %format!("0x{}", hex::encode(worker_address.0)),
                    "Community inference worker started - polling for jobs"
                );
                let mut decline_tasks = tokio::task::JoinSet::new();
                let mut failed_claim_rounds: u32 = 0;
                loop {
                    while let Some(result) = decline_tasks.try_join_next() {
                        if let Err(error) = result {
                            tracing::warn!(%error, "community decline task failed");
                        }
                    }
                    if worker_shutdown
                        .as_ref()
                        .is_some_and(|receiver| *receiver.borrow())
                    {
                        break;
                    }
                    let claim_body = rpc::ClaimWorkRequest {
                        worker_id: worker_id_w.clone(),
                        capabilities: vec!["inference".to_string()],
                        model_id: worker_model_id.clone(),
                        execution_profile:
                            arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE
                                .to_string(),
                    };
                    let mut claims = tokio::task::JoinSet::new();
                    for addr in &community_rpc_targets_w {
                        let client = client.clone();
                        let body = claim_body.clone();
                        let target = addr.clone();
                        let keypair = worker_keypair.clone();
                        claims.spawn(async move {
                            let Ok(response) = post_signed_community(
                                &client,
                                &target,
                                rpc::COMMUNITY_CLAIM_WORK_PATH,
                                body,
                                &keypair,
                                std::time::Duration::from_secs(35),
                            )
                            .await
                            else {
                                return ClaimPoll::Unreachable;
                            };
                            let status = response.status();
                            if status == reqwest::StatusCode::NOT_FOUND {
                                return ClaimPoll::NotRegistered(target);
                            }
                            if !status.is_success() {
                                return ClaimPoll::Unreachable;
                            }
                            let Ok(job) = response.json::<serde_json::Value>().await else {
                                return ClaimPoll::Unreachable;
                            };
                            if job.get("status").and_then(|s| s.as_str()) == Some("work") {
                                ClaimPoll::Work(target, job)
                            } else {
                                ClaimPoll::Idle
                            }
                        });
                    }

                    let mut claimed: Option<(String, serde_json::Value)> = None;
                    let mut answered = false;
                    let mut unregistered: Vec<String> = Vec::new();
                    while let Some(res) = claims.join_next().await {
                        match res {
                            Ok(ClaimPoll::Work(target, job)) => {
                                claimed = Some((target, job));
                                break;
                            }
                            Ok(ClaimPoll::Idle) => answered = true,
                            Ok(ClaimPoll::NotRegistered(coordinator)) => {
                                unregistered.push(coordinator)
                            }
                            Ok(ClaimPoll::Unreachable) | Err(_) => {}
                        }
                    }
                    for coordinator in unregistered {
                        reregister_w.request(&coordinator);
                    }
                    if claimed.is_some() {
                        let decline_client = client.clone();
                        let decline_worker = worker_id_w.clone();
                        let decline_keypair = worker_keypair.clone();
                        decline_tasks.spawn(async move {
                            while let Some(result) = claims.join_next().await {
                                let Ok(ClaimPoll::Work(coordinator, job)) = result else {
                                    continue;
                                };
                                decline_community_assignment(
                                    decline_client.clone(),
                                    coordinator,
                                    job,
                                    decline_worker.clone(),
                                    decline_keypair.clone(),
                                    "worker already accepted a concurrent coordinator job",
                                )
                                .await;
                            }
                        });
                    }

                    if worker_shutdown
                        .as_ref()
                        .is_some_and(|receiver| *receiver.borrow())
                    {
                        if let Some((coordinator, job)) = claimed.take() {
                            decline_tasks.spawn(decline_community_assignment(
                                client.clone(),
                                coordinator,
                                job,
                                worker_id_w.clone(),
                                worker_keypair.clone(),
                                "worker is shutting down before compute admission",
                            ));
                        }
                        break;
                    }

                    {
                        let Some((winner, job)) = claimed else {
                            failed_claim_rounds = if answered {
                                0
                            } else {
                                failed_claim_rounds.saturating_add(1)
                            };
                            status_w.set_state(if answered {
                                WorkerState::Polling
                            } else {
                                WorkerState::Reconnecting
                            });
                            if sleep_or_runtime_shutdown(
                                &mut worker_shutdown,
                                arc_node::community_worker::claim_retry_delay(failed_claim_rounds),
                            )
                            .await
                            {
                                break;
                            }
                            continue;
                        };
                        failed_claim_rounds = 0;
                        status_w.set_state(WorkerState::Polling);
                        status_w.record_claim();
                        let Some(worker_execution_permit) = worker_execution_gate.try_enter() else {
                            decline_community_assignment(
                                client.clone(),
                                winner,
                                job,
                                worker_id_w.clone(),
                                worker_keypair.clone(),
                                "worker is quiescing for desktop update",
                            )
                            .await;
                            status_w.record_outcome(JobOutcome::Declined);
                            continue;
                        };

                        let job_id = job
                            .get("job_id")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        let input = job
                            .get("input")
                            .and_then(|s| s.as_str())
                            .unwrap_or("")
                            .to_string();
                        let assignment_max_tokens = job
                            .get("max_tokens")
                            .and_then(serde_json::Value::as_u64)
                            .and_then(|value| u32::try_from(value).ok());
                        let max_tokens = assignment_max_tokens.unwrap_or(0);
                        if job_id.is_empty() {
                            tracing::warn!(
                                seed = %winner,
                                "coordinator returned a community assignment without a job_id"
                            );
                            status_w.record_outcome(JobOutcome::Declined);
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                            continue;
                        }
                        let assignment_model_id = job
                            .get("model_id")
                            .and_then(|value| value.as_str())
                            .and_then(|value| {
                                let bare = value
                                    .strip_prefix("0x")
                                    .or_else(|| value.strip_prefix("0X"))
                                    .unwrap_or(value);
                                Hash256::from_hex(bare).ok()
                            });
                        let assignment_transaction_domain = job
                            .get("transaction_domain")
                            .and_then(|value| value.as_str())
                            .and_then(|value| {
                                let bare = value
                                    .strip_prefix("0x")
                                    .or_else(|| value.strip_prefix("0X"))
                                    .unwrap_or(value);
                                Hash256::from_hex(bare).ok()
                            });
                        let transaction_domain_required = job
                            .get("transaction_domain_required")
                            .and_then(|value| value.as_bool())
                            .unwrap_or(false);
                        let transaction_domain_is_malformed = job
                            .get("transaction_domain")
                            .is_some_and(|value| !value.is_null())
                            && assignment_transaction_domain.is_none();
                        let required_transaction_domain_is_missing =
                            transaction_domain_required && assignment_transaction_domain.is_none();
                        let assignment_model_matches =
                            assignment_model_id == Some(worker_model_id_hash);
                        let assignment_execution_profile_matches = job
                            .get("execution_profile")
                            .and_then(|value| value.as_str())
                            == Some(
                                arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE,
                            );
                        let deadline_anchor = tokio::time::Instant::now();
                        let now_unix_ms = chrono::Utc::now().timestamp_millis();
                        let assignment_submit_window = job
                            .get("submitted_at_unix_ms")
                            .and_then(serde_json::Value::as_i64)
                            .ok_or_else(|| {
                                "assignment omitted an integer submitted_at_unix_ms".to_string()
                            })
                            .and_then(|submitted_at_unix_ms| {
                                job.get("expires_at_unix_ms")
                                    .and_then(serde_json::Value::as_u64)
                                    .ok_or_else(|| {
                                        "assignment omitted an integer expires_at_unix_ms"
                                            .to_string()
                                    })
                                    .and_then(|expires_at_unix_ms| {
                                        community_submit_window(
                                            submitted_at_unix_ms,
                                            expires_at_unix_ms,
                                            now_unix_ms,
                                        )
                                    })
                            });
                        if !assignment_model_matches
                            || !assignment_execution_profile_matches
                            || transaction_domain_is_malformed
                            || required_transaction_domain_is_missing
                            || assignment_submit_window.is_err()
                            || input.is_empty()
                            || input.len() > 32_768
                            || assignment_max_tokens.is_none()
                            || max_tokens == 0
                            || max_tokens > rpc::INFERENCE_RUN_MAX_TOKENS
                        {
                            let reason = if !assignment_model_matches {
                                "assignment omitted or mismatched the worker's exact model artifact"
                                    .to_string()
                            } else if !assignment_execution_profile_matches {
                                "assignment omitted or mismatched the canonical INT8 execution profile"
                                    .to_string()
                            } else if transaction_domain_is_malformed {
                                "assignment carried a malformed recovery transaction domain"
                                    .to_string()
                            } else if required_transaction_domain_is_missing {
                                "assignment requires recovery-domain signing but omitted the transaction domain"
                                    .to_string()
                            } else if let Err(error) = &assignment_submit_window {
                                error.clone()
                            } else {
                                format!(
                                    "invalid assignment bounds (input_bytes={}, max_tokens={})",
                                    input.len(),
                                    max_tokens
                                )
                            };
                            tracing::warn!(
                                job_id,
                                seed = %winner,
                                reason,
                                "declining malformed community assignment"
                            );
                            let failure = rpc::WorkResult {
                                output_tokens: None,
                                job_id: job_id.clone(),
                                worker_id: worker_id_w.clone(),
                                success: false,
                                declined: !assignment_model_matches
                                    || !assignment_execution_profile_matches,
                                output: String::new(),
                                output_hash: String::new(),
                                tokens_generated: 0,
                                total_ms: 0,
                                ms_per_token: 0,
                                engine: String::new(),
                                error: Some(reason),
                                signed_attestation_hex: None,
                            };
                            let _ = post_signed_community(
                                &client,
                                &winner,
                                rpc::COMMUNITY_SUBMIT_WORK_PATH,
                                failure,
                                &worker_keypair,
                                std::time::Duration::from_secs(10),
                            )
                            .await;
                            status_w.record_outcome(JobOutcome::Declined);
                            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                            continue;
                        }
                        let submission_deadline = deadline_anchor
                            .checked_add(assignment_submit_window.expect(
                                "the malformed-assignment branch rejects invalid deadlines",
                            ))
                            .expect("the protocol submission window fits Tokio's Instant");

                        let input_preview: String = input.chars().take(40).collect();

                        tracing::info!(
                            "Claimed job {} from {}: {:?} (max_tokens={})",
                            job_id,
                            winner,
                            input_preview,
                            max_tokens
                        );

                        let start = std::time::Instant::now();
                        let inference_model = model.clone();
                        let inference_tokens = inference_model.encode(&input);
                        let generation_error = if inference_tokens.is_empty() {
                            Some("assigned prompt encoded to zero tokens".to_string())
                        } else {
                            inference_model
                                .preflight_generation(inference_tokens.len(), max_tokens)
                                .err()
                                .map(|error| error.to_string())
                        };
                        if let Some(error) = generation_error {
                            let error = format!(
                                "{error}; worker_context_helper_admitted={}",
                                community_generation_fits_context(
                                    inference_tokens.len(),
                                    max_tokens,
                                    inference_model.config.max_seq,
                                )
                            );
                            tracing::warn!(
                                job_id,
                                seed = %winner,
                                %error,
                                "declining community assignment before blocking compute"
                            );
                            let failure = rpc::WorkResult {
                                output_tokens: None,
                                job_id: job_id.clone(),
                                worker_id: worker_id_w.clone(),
                                success: false,
                                declined: true,
                                output: String::new(),
                                output_hash: String::new(),
                                tokens_generated: 0,
                                total_ms: 0,
                                ms_per_token: 0,
                                engine: String::new(),
                                error: Some(format!("invalid generation context: {error}")),
                                signed_attestation_hex: None,
                            };
                            let _ = submit_community_result_with_retry(
                                &client,
                                &winner,
                                &failure,
                                &worker_keypair,
                                submission_deadline,
                            )
                            .await;
                            status_w.record_outcome(JobOutcome::Declined);
                            continue;
                        }
                        let worker_execution_for_compute = worker_execution_permit.clone();
                        let compute_pool_for_job = compute_pool_w.clone();
                        status_w.set_state(WorkerState::Computing);
                        let inference = tokio::task::spawn_blocking(move || {
                            let _worker_execution_permit = worker_execution_for_compute;
                            let _keep_awake = KeepAwake::begin(prevent_sleep_during_jobs);
                            compute_pool_for_job.install(|| {
                                let (generated, hash) = inference_model
                                    .try_generate(
                                        &inference_tokens,
                                        max_tokens,
                                        &inference_model.config.eos_tokens,
                                    )
                                    .map_err(|error| {
                                        let helper_admitted = community_generation_fits_context(
                                            inference_tokens.len(),
                                            max_tokens,
                                            inference_model.config.max_seq,
                                        );
                                        format!(
                                            "{error}; worker_context_helper_admitted={helper_admitted}"
                                        )
                                    })?;
                                let output_text = inference_model.decode(&generated);
                                Ok::<_, String>((generated, hash, output_text))
                            })
                        })
                        .await;
                        status_w.set_state(WorkerState::Polling);
                        let (generated, hash, output_text) = match inference {
                            Ok(Ok(result)) => result,
                            Ok(Err(error)) => {
                                tracing::error!(
                                    job_id,
                                    seed = %winner,
                                    %error,
                                    "community inference worker task failed"
                                );
                                let failure = rpc::WorkResult {
                                    output_tokens: None,
                                    job_id: job_id.clone(),
                                    worker_id: worker_id_w.clone(),
                                    success: false,
                                    declined: false,
                                    output: String::new(),
                                    output_hash: String::new(),
                                    tokens_generated: 0,
                                    total_ms: 0,
                                    ms_per_token: 0,
                                    engine: String::new(),
                                    error: Some(format!("local inference task failed: {error}")),
                                    signed_attestation_hex: None,
                                };
                                let _ = submit_community_result_with_retry(
                                    &client,
                                    &winner,
                                    &failure,
                                    &worker_keypair,
                                    submission_deadline,
                                )
                                .await;
                                status_w.record_outcome(JobOutcome::Failed);
                                continue;
                            }
                            Err(error) => {
                                tracing::error!(
                                    job_id,
                                    seed = %winner,
                                    %error,
                                    "community inference worker blocking task aborted"
                                );
                                let failure = rpc::WorkResult {
                                    output_tokens: None,
                                    job_id: job_id.clone(),
                                    worker_id: worker_id_w.clone(),
                                    success: false,
                                    declined: false,
                                    output: String::new(),
                                    output_hash: String::new(),
                                    tokens_generated: 0,
                                    total_ms: 0,
                                    ms_per_token: 0,
                                    engine: String::new(),
                                    error: Some(format!("local inference task aborted: {error}")),
                                    signed_attestation_hex: None,
                                };
                                let _ = submit_community_result_with_retry(
                                    &client,
                                    &winner,
                                    &failure,
                                    &worker_keypair,
                                    submission_deadline,
                                )
                                .await;
                                status_w.record_outcome(JobOutcome::Failed);
                                continue;
                            }
                        };
                        let elapsed_ms = start.elapsed().as_millis() as u64;
                        let tokens_gen = generated.len() as u64;
                        let ms_per_tok = elapsed_ms.checked_div(tokens_gen).unwrap_or(0);

                        tracing::info!(
                            "Job {} done: {} tokens in {}ms = {} ms/tok",
                            job_id,
                            tokens_gen,
                            elapsed_ms,
                            ms_per_tok
                        );

                        let Some(mut store_for_signing) = attestation_nonce_store.take() else {
                            let reason = String::from(
                                "durable community worker attestation nonce store was unavailable before signing",
                            );
                            tracing::error!(
                                job_id,
                                seed = %winner,
                                %reason,
                                "Stopping whole-model community worker without signing or submitting"
                            );
                            failure_control.halt_on_attestation_failure(reason);
                            break;
                        };
                        let signing_keypair = worker_keypair.clone();
                        let signing_input = input.clone();
                        let signed_attempt = tokio::task::spawn_blocking(move || {
                            use arc_node::worker_attestation_nonce::reserve_and_sign_community_attestation;

                            let outcome = reserve_and_sign_community_attestation(
                                &mut store_for_signing,
                                &signing_keypair,
                                worker_model_id_hash,
                                &signing_input,
                                hash,
                                assignment_transaction_domain,
                            );
                            (store_for_signing, outcome)
                        })
                        .await;
                        let signed_attestation = match signed_attempt {
                            Ok((returned_store, Ok(signed))) => {
                                attestation_nonce_store = Some(returned_store);
                                signed
                            }
                            Ok((returned_store, Err(error))) => {
                                attestation_nonce_store = Some(returned_store);
                                let reason = format!(
                                    "durable community worker attestation nonce reservation failed: {error}"
                                );
                                tracing::error!(
                                    job_id,
                                    seed = %winner,
                                    %error,
                                    "Refusing to sign or submit community result after durable attestation nonce failure; stopping worker admission"
                                );
                                failure_control.halt_on_attestation_failure(reason);
                                break;
                            }
                            Err(error) => {
                                let reason = format!(
                                    "durable community worker attestation signing task aborted: {error}"
                                );
                                tracing::error!(
                                    job_id,
                                    seed = %winner,
                                    %error,
                                    "Refusing to sign or submit community result after attestation task abort; stopping worker admission"
                                );
                                failure_control.halt_on_attestation_failure(reason);
                                break;
                            }
                        };
                        let attestation_hash =
                            format!("0x{}", signed_attestation.transaction.hash.to_hex());
                        tracing::debug!(
                            job_id,
                            attestation_nonce = signed_attestation.nonce,
                            %attestation_hash,
                            "Signed community worker attestation with durable monotonic nonce"
                        );

                        let result_body = arc_node::community_worker::successful_work_result(
                            &job,
                            job_id.clone(),
                            worker_address,
                            generated,
                            output_text,
                            elapsed_ms,
                            Some(signed_attestation.signed_attestation_hex),
                        );

                        let submit_outcome = submit_community_result_with_retry(
                            &client,
                            &winner,
                            &result_body,
                            &worker_keypair,
                            submission_deadline,
                        )
                        .await;
                        status_w.record_outcome(match &submit_outcome {
                            CommunitySubmitOutcome::Accepted { body } => JobOutcome::Completed {
                                verified:
                                    arc_node::community_worker::submit_response_is_quorum_verified(
                                        body,
                                    ),
                            },
                            CommunitySubmitOutcome::Rejected { .. }
                            | CommunitySubmitOutcome::DeadlineExceeded
                            | CommunitySubmitOutcome::LocalError => JobOutcome::Failed,
                        });
                        if matches!(submit_outcome, CommunitySubmitOutcome::Rejected { .. })
                            && let Some(body) = submit_outcome.response_body()
                        {
                            tracing::debug!(
                                job_id,
                                seed = %winner,
                                body = %community_log_body(body),
                                "community work submission rejected by coordinator"
                            );
                        }
                    }
                    if sleep_or_runtime_shutdown(
                        &mut worker_shutdown,
                        std::time::Duration::from_millis(500),
                    )
                    .await
                    {
                        break;
                    }
                }
                while let Some(result) = decline_tasks.join_next().await {
                    if let Err(error) = result {
                        tracing::warn!(%error, "community decline task failed during shutdown");
                    }
                }
                drop(attestation_nonce_store);
                tracing::info!("Community inference worker stopped at the lifecycle barrier");
            }));
            tracing::info!("Community inference worker loop spawned");
        }
    }

    if let Some(prepared_shard_worker) = prepared_shard_worker {
        match community_shard_cli::spawn_integrated_worker(
            prepared_shard_worker,
            Arc::new(validator_keypair.clone()),
            native_request_admission.worker_execution_gate(),
            background_admission_shutdown_rx.clone(),
        ) {
            Ok(shard_worker_task) => runtime_tasks.push(shard_worker_task),
            Err(error) => {
                return Err(abort_early_startup_with_error(
                    error,
                    startup_rpc_server.take(),
                    eth_server_task,
                    state.as_ref(),
                    &native_request_admission,
                    &shutdown_tx,
                    &background_admission_shutdown_tx,
                    &runtime_shutdown_tx,
                    &mut runtime_tasks,
                    arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
                )
                .await);
            }
        }
    }

    let coordinator_seed_rpcs = coordinator_rpc_bases;

    let compute_threads =
        if matches.value_source("threads") == Some(clap::parser::ValueSource::CommandLine) {
            cli.threads
        } else {
            node_cfg.inference.threads
        };

    let community_twin = arc_node::twin::TwinConfig {
        twin_execution: cli.community_twin_execution,
        demand_pump: cli.community_demand_pump,
        demand_dry_run: cli.community_demand_dry_run,
        spot_check_per_mille: cli.community_twin_spot_check_per_mille,
        demand_interval_secs: cli.community_demand_interval_secs,
        demand_max_groups: cli.community_demand_max_groups,
        demand_reserve_workers: cli.community_demand_reserve_workers,
        demand_groups_per_hour: cli.community_demand_groups_per_hour,
    };
    let community_profiles = rpc::CommunityProfileServing {
        verify: community_verify_profiles,
        interleaved_rope_qk,
        interleaved_rope_shard_infos,
    };
    let rpc_result = if let Some(startup_server) = startup_rpc_server.take() {
        rpc::serve_on_startup_server(
            startup_server,
            state.clone(),
            mempool,
            validator_address,
            Some(Arc::new(validator_keypair)),
            stake,
            boot_time,
            peer_count,
            inference_model,
            candle_engine,
            candle_model_id,
            model_artifact_id,
            Some(dag_validators),
            Some(dag_round),
            Some(dag_committed),
            rpc_consensus_engine,
            shard_infos,
            coordinator_seed_rpcs,
            community_rpc_bases,
            compute_threads,
            compute_pool,
            genesis_chain_identity,
            cli.enable_community_rewards_v1,
            native_serving,
            native_request_admission.clone(),
            Some(shutdown_rx),
            transport_wire_policy,
            community_twin,
            cli.community_release_on_verification,
            community_profiles,
            cli.community_shard_coordinator,
        )
        .await
    } else {
        rpc::serve(
            rpc_listener,
            state.clone(),
            mempool,
            validator_address,
            Some(Arc::new(validator_keypair)),
            stake,
            boot_time,
            peer_count,
            inference_model,
            candle_engine,
            candle_model_id,
            model_artifact_id,
            Some(dag_validators),
            Some(dag_round),
            Some(dag_committed),
            rpc_consensus_engine,
            shard_infos,
            coordinator_seed_rpcs,
            community_rpc_bases,
            compute_threads,
            compute_pool,
            genesis_chain_identity,
            cli.enable_community_rewards_v1,
            native_serving,
            native_request_admission.clone(),
            Some(shutdown_rx),
            transport_wire_policy,
            community_twin,
            cli.community_release_on_verification,
            community_profiles,
            cli.community_shard_coordinator,
        )
        .await
    };

    if let Some(handle) = native_runtime_handle.take() {
        tracing::info!("stopping the native worker runtime");
        native_runtime_cancel.store(true, std::sync::atomic::Ordering::Release);
        handle.shutdown();
    }

    if finalize_post_rpc_shutdown(
        rpc_result,
        eth_server_task,
        state.as_ref(),
        &native_request_admission,
        &shutdown_requested,
        &shutdown_tx,
        &background_admission_shutdown_tx,
        &runtime_shutdown_tx,
        &mut runtime_tasks,
        consensus_thread,
        &desktop_shutdown_receipt,
        whole_worker_fatal_error.as_ref(),
    )
    .await?
    {
        tracing::info!(
            "RPC handlers drained, node writers joined, WAL durability barrier completed, and the desktop receipt was acknowledged; shutdown is clean"
        );
        exit_after_clean_shutdown();
    }
    Ok(())
}

#[cfg(test)]
mod integrated_shard_worker_tests {
    use super::*;

    const TEST_COORDINATOR_ID: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";
    const TEST_TRANSACTION_DOMAIN: &str =
        "2222222222222222222222222222222222222222222222222222222222222222";
    const TEST_EXPECTED_MODEL_ID: &str =
        "3333333333333333333333333333333333333333333333333333333333333333";

    fn base_shard_worker_args() -> Vec<&'static str> {
        vec![
            "arc-node",
            "--community-shard-worker",
            "--model",
            "/tmp/test-model.gguf",
            "--validator-key-file",
            "/tmp/worker.key",
            "--community-shard-coordinator-url",
            "https://coordinator.example.com",
            "--community-shard-coordinator-id",
            TEST_COORDINATOR_ID,
            "--community-shard-transaction-domain",
            TEST_TRANSACTION_DOMAIN,
            "--community-shard-expected-model-id",
            TEST_EXPECTED_MODEL_ID,
            "--community-shard-max-working-set-bytes",
            "536870912",
        ]
    }

    fn parse_cli_and_matches(args: &[&str]) -> (Cli, clap::ArgMatches) {
        let cli = Cli::try_parse_from(args).unwrap();
        let matches = Cli::command().try_get_matches_from(args).unwrap();
        (cli, matches)
    }

    #[test]
    fn integrated_shard_worker_parses_explicit_pins_and_defaults_to_one_thread() {
        let args = base_shard_worker_args();
        let (cli, matches) = parse_cli_and_matches(&args);
        let threads =
            resolve_integrated_shard_threads(matches.value_source("threads"), cli.threads);
        assert_eq!(threads, community_shard_cli::DEFAULT_WORKER_THREADS);
        assert!(identity_requires_persistent_role(&cli, &[]));
        let (spec, validated) =
            validate_community_shard_worker_role(&cli, 0, &[], false, threads, 4)
                .unwrap()
                .expect("shard worker launch spec expected");
        assert_eq!(spec.threads, 1);
        assert_eq!(
            spec.max_kv_cache_bytes,
            arc_node::community_shard_executor::DEFAULT_MAX_KV_CACHE_BYTES
        );
        assert_eq!(
            validated.normalized_coordinator_url,
            "https://coordinator.example.com"
        );
        assert_eq!(spec.coordinator_id, Hash256([0x11; 32]));
        assert_eq!(spec.transaction_domain, Hash256([0x22; 32]));
        assert_eq!(spec.expected_model_id, Hash256([0x33; 32]));
    }

    #[test]
    fn integrated_shard_worker_respects_explicit_threads_and_rejects_zero() {
        let mut args = base_shard_worker_args();
        args.extend(["--threads", "2"]);
        let (cli, matches) = parse_cli_and_matches(&args);
        let threads =
            resolve_integrated_shard_threads(matches.value_source("threads"), cli.threads);
        assert_eq!(threads, 2);
        let (spec, _) = validate_community_shard_worker_role(&cli, 0, &[], false, threads, 4)
            .unwrap()
            .expect("shard worker launch spec expected");
        assert_eq!(spec.threads, 2);

        let mut zero_args = base_shard_worker_args();
        zero_args.extend(["--threads", "0"]);
        let (zero_cli, zero_matches) = parse_cli_and_matches(&zero_args);
        let zero_threads = resolve_integrated_shard_threads(
            zero_matches.value_source("threads"),
            zero_cli.threads,
        );
        assert_eq!(zero_threads, 0);
        let error = validate_community_shard_worker_role(&zero_cli, 0, &[], false, zero_threads, 4)
            .unwrap_err();
        assert!(error.to_string().contains("--threads must be at least 1"));
    }

    #[test]
    fn integrated_shard_worker_requires_all_immutable_pins_and_budget() {
        let removable_pairs = [
            ("--model", "--model"),
            (
                "--community-shard-coordinator-url",
                "--community-shard-coordinator-url",
            ),
            (
                "--community-shard-coordinator-id",
                "--community-shard-coordinator-id",
            ),
            (
                "--community-shard-transaction-domain",
                "--community-shard-transaction-domain",
            ),
            (
                "--community-shard-expected-model-id",
                "--community-shard-expected-model-id",
            ),
            (
                "--community-shard-max-working-set-bytes",
                "--community-shard-max-working-set-bytes",
            ),
        ];
        for (flag, expected_fragment) in removable_pairs {
            let mut args = base_shard_worker_args();
            let idx = args.iter().position(|entry| *entry == flag).unwrap();
            args.drain(idx..=idx + 1);
            let cli = Cli::try_parse_from(&args).unwrap();
            let error =
                validate_community_shard_worker_role(&cli, 0, &[], false, 1, 4).unwrap_err();
            assert!(
                error.to_string().contains(expected_fragment),
                "missing {flag} should mention {expected_fragment}, got: {error}"
            );
        }

        let mut int8_args = base_shard_worker_args();
        let idx = int8_args
            .iter()
            .position(|entry| *entry == "--model")
            .unwrap();
        int8_args[idx + 1] = "/tmp/model.arc-int8";
        let cli = Cli::try_parse_from(&int8_args).unwrap();
        let error = validate_community_shard_worker_role(&cli, 0, &[], false, 1, 4).unwrap_err();
        assert!(error.to_string().contains(".arc-int8"));

        let zero_hash = "0000000000000000000000000000000000000000000000000000000000000000";
        for hash_flag in [
            "--community-shard-coordinator-id",
            "--community-shard-transaction-domain",
            "--community-shard-expected-model-id",
        ] {
            let mut args = base_shard_worker_args();
            let idx = args.iter().position(|entry| *entry == hash_flag).unwrap();
            args[idx + 1] = zero_hash;
            assert!(Cli::try_parse_from(&args).is_err());
        }
    }

    #[test]
    fn integrated_shard_worker_rejects_pin_flags_without_mode_flag() {
        let parse_err = Cli::try_parse_from([
            "arc-node",
            "--community-shard-coordinator-url",
            "https://coordinator.example.com",
        ]);
        assert!(parse_err.is_err());

        let mut cli = Cli::try_parse_from(["arc-node"]).unwrap();
        cli.community_shard_max_working_set_bytes = Some(536_870_912);
        let error = validate_community_shard_worker_role(&cli, 0, &[], false, 1, 4).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("require --community-shard-worker")
        );
    }

    #[test]
    fn integrated_shard_worker_rejects_incompatible_roles_and_capability_mixing() {
        let base = Cli::try_parse_from(base_shard_worker_args()).unwrap();
        assert!(validate_community_shard_worker_role(&base, 500_000, &[], false, 1, 4).is_err());
        assert!(
            validate_community_shard_worker_role(
                &base,
                0,
                &["https://other.example.com".to_string()],
                false,
                1,
                4,
            )
            .is_err()
        );
        assert!(validate_community_shard_worker_role(&base, 0, &[], true, 1, 4).is_err());

        let conflicting_flag_sets: &[&[&str]] = &[
            &["--full-integer-worker"],
            &["--no-community"],
            &["--community"],
            &["--community-mode"],
            &["--community-shard-coordinator"],
            &["--enable-community-rewards-v1"],
            &["--tokenizer-only"],
            &["--enable-i16"],
            &["--shard-range", "0:4"],
            &["--shard-start", "0", "--shard-end", "4"],
            &["--auto-shard-join"],
            &["--shard-hosts", "127.0.0.1:9944"],
            &["--proposer-mode"],
            &["--community-twin-execution"],
            &["--community-region-probe"],
        ];
        for extra in conflicting_flag_sets {
            let mut args = base_shard_worker_args();
            args.extend_from_slice(extra);
            let cli = Cli::try_parse_from(&args).unwrap();
            assert!(
                validate_community_shard_worker_role(&cli, 0, &[], false, 1, 4).is_err(),
                "extra flags {extra:?} must be rejected in --community-shard-worker mode"
            );
        }

        let mut combined_full = base_shard_worker_args();
        combined_full.extend([
            "--full-integer-worker",
            "--community-rpc-url",
            "https://seed.example.com",
        ]);
        let combined_cli = Cli::try_parse_from(&combined_full).unwrap();
        let full_err = validate_full_integer_worker_role(
            &combined_cli,
            0,
            &["https://seed.example.com".to_string()],
        )
        .unwrap_err();
        assert!(
            full_err
                .to_string()
                .contains("incompatible with --community-shard-worker")
        );

        #[cfg(feature = "benchmark-tools")]
        {
            let mut bench_args = base_shard_worker_args();
            bench_args.extend(["--benchmark", "--insecure-dev-validator-seed"]);
            let bench_cli = Cli::try_parse_from(&bench_args).unwrap();
            assert!(validate_benchmark_runtime(&bench_cli, "127.0.0.1:9944", &[], &[], 1).is_err());
        }
    }

    #[test]
    fn integrated_shard_worker_requires_persistent_identity_and_forbids_ephemeral_or_seed() {
        let cli = Cli::try_parse_from(base_shard_worker_args()).unwrap();
        assert!(identity_requires_persistent_role(&cli, &[]));
        assert!(
            validate_identity_runtime(&cli, "127.0.0.1:9944", &[], &[], false, false, 0).is_err()
        );
        let mut seed_args = base_shard_worker_args();
        seed_args.extend([
            "--validator-seed",
            "dev-seed",
            "--insecure-dev-validator-seed",
        ]);
        let seed_cli = Cli::try_parse_from(&seed_args).unwrap();
        assert!(
            validate_identity_runtime(&seed_cli, "127.0.0.1:9944", &[], &[], false, true, 0)
                .is_err()
        );
        let allow_ephemeral =
            validate_identity_runtime(&cli, "127.0.0.1:9944", &[], &[], true, false, 0).unwrap();
        assert!(!allow_ephemeral);
    }

    #[test]
    fn integrated_shard_worker_enforces_https_or_explicit_literal_loopback() {
        let mut remote_http = base_shard_worker_args();
        let idx = remote_http
            .iter()
            .position(|entry| *entry == "--community-shard-coordinator-url")
            .unwrap();
        remote_http[idx + 1] = "http://coordinator.example.com:9090";
        remote_http.push("--community-shard-allow-insecure-for-loopback");
        let remote_cli = Cli::try_parse_from(&remote_http).unwrap();
        assert!(validate_community_shard_worker_role(&remote_cli, 0, &[], false, 1, 4).is_err());

        let mut loopback_http = base_shard_worker_args();
        let idx = loopback_http
            .iter()
            .position(|entry| *entry == "--community-shard-coordinator-url")
            .unwrap();
        loopback_http[idx + 1] = "http://127.0.0.1:9090";
        let blocked_cli = Cli::try_parse_from(&loopback_http).unwrap();
        assert!(validate_community_shard_worker_role(&blocked_cli, 0, &[], false, 1, 4).is_err());

        loopback_http.push("--community-shard-allow-insecure-for-loopback");
        let allowed_cli = Cli::try_parse_from(&loopback_http).unwrap();
        let (_, validated) =
            validate_community_shard_worker_role(&allowed_cli, 0, &[], false, 1, 4)
                .unwrap()
                .expect("loopback HTTP with explicit opt-in should validate");
        assert_eq!(
            validated.normalized_coordinator_url,
            "http://127.0.0.1:9090"
        );
    }

    #[test]
    fn integrated_shard_worker_transaction_domain_guard_handles_none_match_and_mismatch() {
        let pinned = Hash256([0x22; 32]);
        let other = Hash256([0x99; 32]);

        validate_pinned_shard_transaction_domain(pinned, None).unwrap();
        validate_pinned_shard_transaction_domain(pinned, Some(pinned)).unwrap();

        let mismatch = validate_pinned_shard_transaction_domain(pinned, Some(other)).unwrap_err();
        assert!(
            mismatch
                .to_string()
                .contains("does not match this node's active local recovery transaction domain")
        );

        let zero_err = validate_pinned_shard_transaction_domain(Hash256::ZERO, None).unwrap_err();
        assert!(
            zero_err
                .to_string()
                .contains("--community-shard-transaction-domain must be nonzero")
        );
    }
}

#[cfg(test)]
mod worker_startup_main_tests {
    use super::*;
    use arc_node::worker_startup::{EarlyWorkerStartupRole, StartupLoadingState, StartupRpcServer};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn early_worker_startup_role_for_cli_matches_eligible_and_ineligible_cli_invocations() {
        let tcp = rpc::RpcListen::Tcp("127.0.0.1:9090".to_string());

        let full_cli = Cli::try_parse_from([
            "arc-node",
            "--full-integer-worker",
            "--model",
            "/tmp/llama2-7b.gguf",
        ])
        .unwrap();
        assert_eq!(
            early_worker_startup_role_for_cli(&full_cli, 0, false, &tcp),
            Some(EarlyWorkerStartupRole::FullIntegerWorker)
        );
        assert_eq!(
            early_worker_startup_role_for_cli(&full_cli, 100, false, &tcp),
            None
        );
        assert_eq!(
            early_worker_startup_role_for_cli(&full_cli, 0, true, &tcp),
            None
        );

        let shard_cli = Cli::try_parse_from([
            "arc-node",
            "--community-shard-worker",
            "--model",
            "/tmp/llama2-7b.gguf",
            "--community-shard-coordinator-url",
            "https://coordinator.example.com",
            "--community-shard-coordinator-id",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "--community-shard-transaction-domain",
            "2222222222222222222222222222222222222222222222222222222222222222",
            "--community-shard-expected-model-id",
            "3333333333333333333333333333333333333333333333333333333333333333",
            "--community-shard-max-working-set-bytes",
            "536870912",
        ])
        .unwrap();
        assert_eq!(
            early_worker_startup_role_for_cli(&shard_cli, 0, false, &tcp),
            Some(EarlyWorkerStartupRole::CommunityShardWorker)
        );

        let plain_model =
            Cli::try_parse_from(["arc-node", "--model", "/tmp/llama2-7b.gguf"]).unwrap();
        assert_eq!(
            early_worker_startup_role_for_cli(&plain_model, 0, false, &tcp),
            None
        );

        let binary_model = Cli::try_parse_from([
            "arc-node",
            "--full-integer-worker",
            "--model",
            "/tmp/llama2-7b.arc-int8",
        ])
        .unwrap();
        assert_eq!(
            early_worker_startup_role_for_cli(&binary_model, 0, false, &tcp),
            None
        );

        let coordinator = Cli::try_parse_from([
            "arc-node",
            "--full-integer-worker",
            "--community-shard-coordinator",
            "--model",
            "/tmp/llama2-7b.gguf",
        ])
        .unwrap();
        assert_eq!(
            early_worker_startup_role_for_cli(&coordinator, 0, false, &tcp),
            None
        );

        let native_runtime = Cli::try_parse_from([
            "arc-node",
            "--full-integer-worker",
            "--native-inference-activation",
            "/tmp/activation.toml",
            "--native-inference-runtime",
            "--model",
            "/tmp/llama2-7b.gguf",
        ])
        .unwrap();
        assert_eq!(
            early_worker_startup_role_for_cli(&native_runtime, 0, false, &tcp),
            None
        );

        #[cfg(unix)]
        {
            let unix = rpc::RpcListen::Unix(PathBuf::from("/tmp/arc-rpc.sock"));
            assert_eq!(
                early_worker_startup_role_for_cli(&full_cli, 0, false, &unix),
                None
            );
            assert_eq!(
                early_worker_startup_role_for_cli(&shard_cli, 0, false, &unix),
                None
            );
        }
    }

    #[test]
    fn prepare_full_integer_worker_model_blocking_honors_cancel_and_reports_real_errors() {
        let cancel_pre = AtomicBool::new(true);
        let canceled =
            prepare_full_integer_worker_model_blocking("/nonexistent/model.gguf", &cancel_pre)
                .err()
                .expect("preset cancel must abort preparation");
        assert!(canceled.is_cancelled());

        let uncancelled = AtomicBool::new(false);
        let missing =
            prepare_full_integer_worker_model_blocking("/nonexistent/model.gguf", &uncancelled)
                .err()
                .expect("missing model file must fail");
        assert!(!missing.is_cancelled());
        assert!(
            missing
                .to_string()
                .contains("cannot establish the exact --model artifact commitment")
        );

        let dir = tempfile::tempdir().unwrap();
        let dir_err =
            prepare_full_integer_worker_model_blocking(dir.path().to_str().unwrap(), &uncancelled)
                .err()
                .expect("directory model path must fail before hashing");
        assert!(!dir_err.is_cancelled());
        assert!(
            dir_err
                .to_string()
                .contains("cannot establish the exact --model artifact commitment")
        );

        let empty = dir.path().join("empty.gguf");
        std::fs::write(&empty, b"").unwrap();
        let empty_err =
            prepare_full_integer_worker_model_blocking(empty.to_str().unwrap(), &uncancelled)
                .err()
                .expect("empty model file must fail before hashing");
        assert!(!empty_err.is_cancelled());
        assert!(
            empty_err
                .to_string()
                .contains("cannot establish the exact --model artifact commitment")
        );

        let corrupt = dir.path().join("corrupt.gguf");
        std::fs::write(&corrupt, b"not-a-valid-gguf-payload").unwrap();
        let load_err =
            prepare_full_integer_worker_model_blocking(corrupt.to_str().unwrap(), &uncancelled)
                .err()
                .expect("corrupt gguf must fail");
        assert!(!load_err.is_cancelled());
        assert!(
            load_err
                .to_string()
                .contains("--full-integer-worker failed to load the deterministic integer model")
        );
    }

    #[test]
    fn validate_community_rewards_v1_state_rejects_missing_activation_height_prebind() {
        let missing = validate_community_rewards_v1_state(true, None)
            .expect_err("rewards v1 without activation height must fail before early bind");
        assert!(
            missing
                .to_string()
                .contains("community_rewards_v1_activation_height")
        );
        validate_community_rewards_v1_state(true, Some(1)).unwrap();
        validate_community_rewards_v1_state(false, None).unwrap();
        validate_community_rewards_v1_state(false, Some(1)).unwrap();

        let state = StateDB::new();
        assert!(
            validate_community_rewards_v1_state(
                true,
                state.community_rewards_v1_activation_height()
            )
            .is_err()
        );
        state.set_community_rewards_v1_activation_height(Some(42));
        validate_community_rewards_v1_state(true, state.community_rewards_v1_activation_height())
            .unwrap();
    }

    fn arm_test_desktop_shutdown_receipt(root: &Path) -> DesktopShutdownReceiptIdentity {
        std::fs::create_dir_all(root).unwrap();
        let canonical_data_dir = root.canonicalize().unwrap();
        let control_dir = canonical_data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        arc_crypto::secret_file::secure_private_directory(&control_dir).unwrap();
        let genesis = canonical_data_dir.join("genesis.toml");
        std::fs::write(&genesis, b"chain_id = \"receipt-test\"\n").unwrap();
        let canonical_genesis = genesis.canonicalize().unwrap();
        let executable = std::env::current_exe().unwrap().canonicalize().unwrap();
        let expected_token = [0x42u8; 32];
        let arm = arc_crypto::secret_file::arm_desktop_shutdown_receipt(
            &canonical_data_dir,
            &expected_token,
            &executable,
            &canonical_genesis,
        )
        .unwrap();
        DesktopShutdownReceiptIdentity {
            data_dir: canonical_data_dir,
            expected_token,
            nonce: arm.nonce,
            executable,
            genesis: canonical_genesis,
        }
    }

    struct ReleaseBlockingOnDrop(Option<std::sync::mpsc::Sender<()>>);

    impl ReleaseBlockingOnDrop {
        fn release(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    impl Drop for ReleaseBlockingOnDrop {
        fn drop(&mut self) {
            self.release();
        }
    }

    struct OwnedBlockingRuntimeTask {
        task: tokio::task::JoinHandle<()>,
        entered_rx: tokio::sync::oneshot::Receiver<()>,
        release_guard: ReleaseBlockingOnDrop,
        shutdown_observed: Arc<AtomicBool>,
        blocking_finished: Arc<AtomicBool>,
    }

    fn spawn_owned_blocking_runtime_task(
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
    ) -> OwnedBlockingRuntimeTask {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let shutdown_observed = Arc::new(AtomicBool::new(false));
        let shutdown_observed_task = Arc::clone(&shutdown_observed);
        let blocking_finished = Arc::new(AtomicBool::new(false));
        let blocking_finished_task = Arc::clone(&blocking_finished);
        let task = tokio::spawn(async move {
            let blocking_handle = tokio::task::spawn_blocking(move || {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                blocking_finished_task.store(true, Ordering::Release);
            });
            if !*shutdown_rx.borrow_and_update() {
                let _ = shutdown_rx.changed().await;
            }
            shutdown_observed_task.store(true, Ordering::Release);
            blocking_handle.await.unwrap();
        });
        OwnedBlockingRuntimeTask {
            task,
            entered_rx,
            release_guard: ReleaseBlockingOnDrop(Some(release_tx)),
            shutdown_observed,
            blocking_finished,
        }
    }

    #[tokio::test]
    async fn post_bind_rpc_failure_cleanup_stops_tasks_syncs_wal_completes_eth_and_preserves_fatal_err()
     {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let producer = hash_bytes(b"post-bind-rpc-failure-producer");
        let genesis_hash = hash_bytes(b"post-bind-rpc-failure-genesis");
        let state = Arc::new(
            StateDB::with_genesis_persistent(&[(producer, 1_000)], &state_dir, genesis_hash)
                .unwrap(),
        );
        assert!(state.is_persistent());

        let admission = arc_node::native_inference::NativeRequestAdmission::new(false);
        let shutdown_requested = AtomicBool::new(false);
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let (bg_tx, mut bg_rx) = tokio::sync::watch::channel(false);
        let (rt_tx, mut rt_rx) = tokio::sync::watch::channel(false);

        let keypair = arc_crypto::KeyPair::generate_ed25519();
        let eth_node = rpc::build_node_state(
            Arc::clone(&state),
            Arc::new(Mempool::new(1_000)),
            keypair.address(),
            Some(Arc::new(keypair)),
            0,
            Instant::now(),
            Arc::new(AtomicU32::new(0)),
            None,
            None,
            None,
            None,
        );
        let eth_completed = Arc::new(AtomicBool::new(false));
        let eth_completed_task = Arc::clone(&eth_completed);
        let eth_shutdown = shutdown_rx.clone();
        let eth_task = tokio::spawn(async move {
            let result = rpc::serve_eth("127.0.0.1:0", eth_node, Some(eth_shutdown)).await;
            eth_completed_task.store(true, Ordering::Release);
            result
        });

        let watcher_joined = Arc::new(AtomicBool::new(false));
        let watcher_joined_task = Arc::clone(&watcher_joined);
        let mut watcher_shutdown = shutdown_rx.clone();
        let worker_joined = Arc::new(AtomicBool::new(false));
        let worker_joined_task = Arc::clone(&worker_joined);
        let mut runtime_tasks = vec![
            tokio::spawn(async move {
                if !*watcher_shutdown.borrow_and_update() {
                    let _ = watcher_shutdown.changed().await;
                }
                watcher_joined_task.store(true, Ordering::Release);
            }),
            tokio::spawn(async move {
                if !*bg_rx.borrow_and_update() {
                    let _ = bg_rx.changed().await;
                }
                worker_joined_task.store(true, Ordering::Release);
            }),
        ];

        let consensus_joined = Arc::new(AtomicBool::new(false));
        let consensus_joined_thread = Arc::clone(&consensus_joined);
        let consensus_state = Arc::clone(&state);
        let consensus_thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap();
            rt.block_on(async move {
                if !*rt_rx.borrow_and_update() {
                    let _ = rt_rx.changed().await;
                }
            });
            consensus_state.execute_block(&[], producer).unwrap();
            consensus_joined_thread.store(true, Ordering::Release);
        });

        let receipt = std::sync::Mutex::new(Some(arm_test_desktop_shutdown_receipt(
            &temp.path().join("desktop-receipt"),
        )));

        tokio::task::yield_now().await;
        assert!(!eth_completed.load(Ordering::Acquire));

        let whole_worker_fatal_error = std::sync::Mutex::new(None);
        let cleanup_result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            finalize_post_rpc_shutdown(
                Err(anyhow::anyhow!("startup router handoff failed")),
                Some(eth_task),
                state.as_ref(),
                &admission,
                &shutdown_requested,
                &shutdown_tx,
                &bg_tx,
                &rt_tx,
                &mut runtime_tasks,
                Some(consensus_thread),
                &receipt,
                &whole_worker_fatal_error,
            ),
        )
        .await
        .expect("post-bind RPC failure cleanup must complete ETH task without hanging");

        let fatal_err = cleanup_result.expect_err("fatal RPC error must be preserved");
        assert!(
            fatal_err
                .to_string()
                .contains("startup router handoff failed")
        );
        assert!(watcher_joined.load(Ordering::Acquire));
        assert!(worker_joined.load(Ordering::Acquire));
        assert!(consensus_joined.load(Ordering::Acquire));
        assert!(eth_completed.load(Ordering::Acquire));
        assert!(runtime_tasks.is_empty());
        assert!(admission.worker_execution_gate().try_enter().is_none());
        assert_eq!(state.height(), 1);
        assert!(
            receipt.lock().unwrap().is_some(),
            "fatal RPC error cleanup must never acknowledge a clean desktop shutdown receipt"
        );

        shutdown_requested.store(true, Ordering::SeqCst);
        let clean_shutdown = finalize_post_rpc_shutdown(
            Ok(()),
            None,
            state.as_ref(),
            &admission,
            &shutdown_requested,
            &shutdown_tx,
            &bg_tx,
            &rt_tx,
            &mut runtime_tasks,
            None,
            &receipt,
            &whole_worker_fatal_error,
        )
        .await
        .expect("clean shutdown path must succeed and acknowledge the armed receipt");
        assert!(clean_shutdown);
        assert!(
            receipt.lock().unwrap().is_none(),
            "clean shutdown path must consume and acknowledge the armed desktop shutdown receipt"
        );

        drop(state);
        let reopened =
            StateDB::with_genesis_persistent(&[(producer, 1_000)], &state_dir, genesis_hash)
                .unwrap();
        assert_eq!(
            reopened.height(),
            1,
            "committed block must survive reopen after final WAL durability barrier"
        );
    }

    #[tokio::test]
    async fn clean_shutdown_withholds_receipt_on_late_worker_failure_and_preserves_rpc_err() {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let producer = hash_bytes(b"late-worker-failure-producer");
        let genesis_hash = hash_bytes(b"late-worker-failure-genesis");
        let state = Arc::new(
            StateDB::with_genesis_persistent(&[(producer, 1_000)], &state_dir, genesis_hash)
                .unwrap(),
        );
        assert!(state.is_persistent());

        let admission = arc_node::native_inference::NativeRequestAdmission::new(false);
        let shutdown_requested = AtomicBool::new(true);
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let (bg_tx, bg_rx) = tokio::sync::watch::channel(false);
        let (rt_tx, mut rt_rx) = tokio::sync::watch::channel(false);
        let (whole_worker_stop_tx, whole_worker_stop_rx) = tokio::sync::watch::channel(false);
        let whole_worker_fatal_error = Arc::new(std::sync::Mutex::new(None));
        let status = Arc::new(arc_node::community_worker::CommunityWorkerStatus::new(
            "0x3333",
            "late-failure-worker",
            1,
            false,
        ));
        status.record_registration_round(1);
        let control = WholeWorkerFailureControl {
            status: Arc::clone(&status),
            whole_worker_stop_tx,
            chain_participation: false,
            background_admission_shutdown_tx: bg_tx.clone(),
            shutdown_tx: shutdown_tx.clone(),
            fatal_error: Arc::clone(&whole_worker_fatal_error),
        };

        let receipt_id =
            arm_test_desktop_shutdown_receipt(&temp.path().join("receipt-late-worker-failure"));
        let receipt_check = receipt_id.clone();
        let receipt = std::sync::Mutex::new(Some(receipt_id));

        let (drain_started_tx, drain_started_rx) = tokio::sync::oneshot::channel::<()>();
        let (allow_fail_tx, allow_fail_rx) = tokio::sync::oneshot::channel::<()>();
        let task_drained = Arc::new(AtomicBool::new(false));
        let task_drained_clone = Arc::clone(&task_drained);
        let task_state = Arc::clone(&state);
        let mut runtime_tasks = vec![tokio::spawn(async move {
            if !*rt_rx.borrow_and_update() {
                let _ = rt_rx.changed().await;
            }
            let _ = drain_started_tx.send(());
            let _ = allow_fail_rx.await;
            task_state.execute_block(&[], producer).unwrap();
            control.halt_on_attestation_failure(
                "late durable attestation nonce reservation failed".to_string(),
            );
            task_drained_clone.store(true, Ordering::Release);
        })];

        let late_result = {
            let finalize_fut = finalize_post_rpc_shutdown(
                Ok(()),
                None,
                state.as_ref(),
                &admission,
                &shutdown_requested,
                &shutdown_tx,
                &bg_tx,
                &rt_tx,
                &mut runtime_tasks,
                None,
                &receipt,
                whole_worker_fatal_error.as_ref(),
            );
            tokio::pin!(finalize_fut);
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::select! {
                    biased;
                    result = &mut finalize_fut => {
                        panic!("finalizer finished before owned runtime task drained: {result:?}");
                    }
                    ready = drain_started_rx => {
                        ready.expect("owned runtime task must observe runtime_shutdown_tx");
                    }
                }
            })
            .await
            .expect("finalizer must enter runtime task drain before timing out");
            assert!(!task_drained.load(Ordering::Acquire));
            assert!(receipt.lock().unwrap().is_some());
            assert!(
                !arc_crypto::secret_file::validate_desktop_shutdown_ack(
                    &receipt_check.data_dir,
                    &receipt_check.expected_token,
                    &receipt_check.nonce,
                    &receipt_check.executable,
                    &receipt_check.genesis,
                )
                .unwrap()
            );

            allow_fail_tx.send(()).unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut finalize_fut)
                .await
                .expect("finalizer must complete after draining task records failure")
        };

        let late_err =
            late_result.expect_err("late worker failure during clean shutdown must fail closed");
        assert!(
            late_err
                .to_string()
                .contains("late durable attestation nonce reservation failed")
        );
        assert!(task_drained.load(Ordering::Acquire));
        assert!(runtime_tasks.is_empty());
        let snapshot = status.snapshot();
        assert_eq!(snapshot.jobs_failed, 1);
        assert_eq!(snapshot.coordinators_registered, 0);
        assert!(*whole_worker_stop_rx.borrow());
        assert!(*bg_rx.borrow());
        assert!(*shutdown_rx.borrow());
        assert_eq!(state.height(), 1);
        assert!(
            receipt.lock().unwrap().is_some(),
            "late worker failure must leave the desktop shutdown receipt armed"
        );
        assert!(
            !arc_crypto::secret_file::validate_desktop_shutdown_ack(
                &receipt_check.data_dir,
                &receipt_check.expected_token,
                &receipt_check.nonce,
                &receipt_check.executable,
                &receipt_check.genesis,
            )
            .unwrap()
        );

        shutdown_requested.store(false, Ordering::SeqCst);
        *whole_worker_fatal_error.lock().unwrap() =
            Some("worker own fatal nonce failure".to_string());
        let own_fatal_err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            finalize_post_rpc_shutdown(
                Ok(()),
                None,
                state.as_ref(),
                &admission,
                &shutdown_requested,
                &shutdown_tx,
                &bg_tx,
                &rt_tx,
                &mut runtime_tasks,
                None,
                &receipt,
                whole_worker_fatal_error.as_ref(),
            ),
        )
        .await
        .expect("unrequested worker fatal shutdown must complete within timeout")
        .expect_err("unrequested worker fatal shutdown must return the worker failure");
        assert!(
            own_fatal_err
                .to_string()
                .contains("worker own fatal nonce failure")
        );
        assert!(receipt.lock().unwrap().is_some());
        assert!(
            !arc_crypto::secret_file::validate_desktop_shutdown_ack(
                &receipt_check.data_dir,
                &receipt_check.expected_token,
                &receipt_check.nonce,
                &receipt_check.executable,
                &receipt_check.genesis,
            )
            .unwrap()
        );
        shutdown_requested.store(true, Ordering::SeqCst);

        *whole_worker_fatal_error.lock().unwrap() =
            Some("late worker error must not mask rpc error".to_string());
        let rpc_err = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            finalize_post_rpc_shutdown(
                Err(anyhow::anyhow!("original rpc server failure")),
                None,
                state.as_ref(),
                &admission,
                &shutdown_requested,
                &shutdown_tx,
                &bg_tx,
                &rt_tx,
                &mut runtime_tasks,
                None,
                &receipt,
                whole_worker_fatal_error.as_ref(),
            ),
        )
        .await
        .expect("rpc precedence check must complete within timeout")
        .expect_err("original rpc error must be preserved");
        assert!(rpc_err.to_string().contains("original rpc server failure"));
        assert!(receipt.lock().unwrap().is_some());
        assert!(
            !arc_crypto::secret_file::validate_desktop_shutdown_ack(
                &receipt_check.data_dir,
                &receipt_check.expected_token,
                &receipt_check.nonce,
                &receipt_check.executable,
                &receipt_check.genesis,
            )
            .unwrap()
        );

        *whole_worker_fatal_error.lock().unwrap() = None;
        let clean_shutdown = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            finalize_post_rpc_shutdown(
                Ok(()),
                None,
                state.as_ref(),
                &admission,
                &shutdown_requested,
                &shutdown_tx,
                &bg_tx,
                &rt_tx,
                &mut runtime_tasks,
                None,
                &receipt,
                whole_worker_fatal_error.as_ref(),
            ),
        )
        .await
        .expect("clean shutdown with no worker failure must complete within timeout")
        .expect("clean shutdown with no worker failure must succeed");
        assert!(clean_shutdown);
        assert!(receipt.lock().unwrap().is_none());
        assert!(
            arc_crypto::secret_file::validate_desktop_shutdown_ack(
                &receipt_check.data_dir,
                &receipt_check.expected_token,
                &receipt_check.nonce,
                &receipt_check.executable,
                &receipt_check.genesis,
            )
            .unwrap()
        );

        drop(state);
        let reopened =
            StateDB::with_genesis_persistent(&[(producer, 1_000)], &state_dir, genesis_hash)
                .unwrap();
        assert_eq!(
            reopened.height(),
            1,
            "block committed during draining task must survive reopen after final WAL sync"
        );
    }

    #[tokio::test]
    async fn early_startup_abort_stops_listener_joins_watchers_and_gates_clean_shutdown() {
        let state = Arc::new(StateDB::new());
        let wire_policy = Arc::new(arc_net::transport::TransportWirePolicy::new(false));
        let admission = arc_node::native_inference::NativeRequestAdmission::new(false);
        let server = StartupRpcServer::start_tcp(
            "127.0.0.1:0",
            StartupLoadingState {
                role: EarlyWorkerStartupRole::FullIntegerWorker,
                state: Arc::clone(&state),
                boot_time: Instant::now(),
                transport_wire_policy: wire_policy,
            },
        )
        .unwrap();
        let addr = server.local_addr();

        let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
        let (bg_tx, _bg_rx) = tokio::sync::watch::channel(false);
        let (rt_tx, _rt_rx) = tokio::sync::watch::channel(false);
        let watcher_joined = Arc::new(AtomicBool::new(false));
        let watcher_joined_task = Arc::clone(&watcher_joined);
        let mut runtime_tasks = vec![tokio::spawn(async move {
            let _ = shutdown_rx.changed().await;
            watcher_joined_task.store(true, Ordering::Release);
        })];

        stop_early_startup_and_join_watchers(
            Some(server),
            &admission,
            &shutdown_tx,
            &bg_tx,
            &rt_tx,
            &mut runtime_tasks,
            arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(watcher_joined.load(Ordering::Acquire));
        assert!(runtime_tasks.is_empty());
        assert!(
            tokio::net::TcpListener::bind(addr).await.is_ok(),
            "startup listener port must be released after abort cleanup"
        );

        let receipt = Arc::new(std::sync::Mutex::new(None));
        let not_requested = AtomicBool::new(false);
        assert!(!complete_startup_shutdown_if_requested(
            &not_requested,
            Some(state.as_ref()),
            &receipt,
        )
        .unwrap());

        let requested = AtomicBool::new(true);
        assert!(
            complete_startup_shutdown_if_requested(&requested, Some(state.as_ref()), &receipt,)
                .unwrap()
        );
    }

    #[tokio::test]
    async fn early_startup_cleanup_drains_owned_blocking_runtime_task_before_receipt_and_preserves_fatal_error()
     {
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        let producer = hash_bytes(b"early-startup-drain-producer");
        let genesis_hash = hash_bytes(b"early-startup-drain-genesis");
        let state = Arc::new(
            StateDB::with_genesis_persistent(&[(producer, 1_000)], &state_dir, genesis_hash)
                .unwrap(),
        );
        let wire_policy = Arc::new(arc_net::transport::TransportWirePolicy::new(false));

        let cancel_server = StartupRpcServer::start_tcp(
            "127.0.0.1:0",
            StartupLoadingState {
                role: EarlyWorkerStartupRole::FullIntegerWorker,
                state: Arc::clone(&state),
                boot_time: Instant::now(),
                transport_wire_policy: Arc::clone(&wire_policy),
            },
        )
        .unwrap();
        let cancel_addr = cancel_server.local_addr();

        let admission = arc_node::native_inference::NativeRequestAdmission::new(false);
        let shutdown_requested = AtomicBool::new(true);
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let (bg_tx, _bg_rx) = tokio::sync::watch::channel(false);
        let (rt_tx, _rt_rx) = tokio::sync::watch::channel(false);
        let mut owned = spawn_owned_blocking_runtime_task(shutdown_rx);
        tokio::time::timeout(std::time::Duration::from_secs(5), owned.entered_rx)
            .await
            .expect("owned blocking runtime task must enter spawn_blocking")
            .unwrap();
        let mut runtime_tasks = vec![owned.task];

        let cancel_receipt_id =
            arm_test_desktop_shutdown_receipt(&temp.path().join("receipt-cancel"));
        let cancel_receipt_check = cancel_receipt_id.clone();
        let cancel_receipt = std::sync::Mutex::new(Some(cancel_receipt_id));

        let cancel_completed = {
            let cancel_fut = complete_early_startup_cancellation(
                Some(cancel_server),
                state.as_ref(),
                &admission,
                &shutdown_requested,
                &shutdown_tx,
                &bg_tx,
                &rt_tx,
                &mut runtime_tasks,
                &cancel_receipt,
                arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
            );
            tokio::pin!(cancel_fut);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut cancel_fut)
                    .await
                    .is_err(),
                "early-startup cancellation must remain pending while owned blocking task runs"
            );
            assert!(owned.shutdown_observed.load(Ordering::Acquire));
            assert!(!owned.blocking_finished.load(Ordering::Acquire));
            assert!(admission.worker_execution_gate().try_enter().is_none());
            assert!(tokio::net::TcpStream::connect(cancel_addr).await.is_err());
            assert!(
                cancel_receipt.lock().unwrap().is_some(),
                "receipt must remain armed while owned blocking runtime task is still running"
            );
            assert!(
                !arc_crypto::secret_file::validate_desktop_shutdown_ack(
                    &cancel_receipt_check.data_dir,
                    &cancel_receipt_check.expected_token,
                    &cancel_receipt_check.nonce,
                    &cancel_receipt_check.executable,
                    &cancel_receipt_check.genesis,
                )
                .unwrap()
            );

            owned.release_guard.release();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut cancel_fut)
                .await
                .expect("early-startup cancellation must complete after blocking task drains")
                .unwrap()
        };
        assert!(cancel_completed);
        assert!(owned.blocking_finished.load(Ordering::Acquire));
        assert!(runtime_tasks.is_empty());
        assert!(
            cancel_receipt.lock().unwrap().is_none(),
            "armed receipt must be acknowledged once owned blocking task joins cleanly"
        );
        assert!(
            arc_crypto::secret_file::validate_desktop_shutdown_ack(
                &cancel_receipt_check.data_dir,
                &cancel_receipt_check.expected_token,
                &cancel_receipt_check.nonce,
                &cancel_receipt_check.executable,
                &cancel_receipt_check.genesis,
            )
            .unwrap()
        );

        let fatal_server = StartupRpcServer::start_tcp(
            "127.0.0.1:0",
            StartupLoadingState {
                role: EarlyWorkerStartupRole::FullIntegerWorker,
                state: Arc::clone(&state),
                boot_time: Instant::now(),
                transport_wire_policy: Arc::clone(&wire_policy),
            },
        )
        .unwrap();
        let fatal_addr = fatal_server.local_addr();
        let fatal_admission = arc_node::native_inference::NativeRequestAdmission::new(false);
        let (fatal_shutdown_tx, fatal_shutdown_rx) = tokio::sync::watch::channel(false);
        let (fatal_bg_tx, _fatal_bg_rx) = tokio::sync::watch::channel(false);
        let (fatal_rt_tx, _fatal_rt_rx) = tokio::sync::watch::channel(false);
        let mut fatal_owned = spawn_owned_blocking_runtime_task(fatal_shutdown_rx);
        tokio::time::timeout(std::time::Duration::from_secs(5), fatal_owned.entered_rx)
            .await
            .expect("fatal-path owned blocking task must enter spawn_blocking")
            .unwrap();
        let mut fatal_runtime_tasks = vec![fatal_owned.task];

        let fatal_err = {
            let abort_fut = abort_early_startup_with_error(
                anyhow::anyhow!("corrupt canonical model"),
                Some(fatal_server),
                None,
                state.as_ref(),
                &fatal_admission,
                &fatal_shutdown_tx,
                &fatal_bg_tx,
                &fatal_rt_tx,
                &mut fatal_runtime_tasks,
                arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
            );
            tokio::pin!(abort_fut);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut abort_fut)
                    .await
                    .is_err(),
                "fatal early-startup abort must drain owned blocking runtime task before returning"
            );
            assert!(fatal_owned.shutdown_observed.load(Ordering::Acquire));
            assert!(!fatal_owned.blocking_finished.load(Ordering::Acquire));
            assert!(tokio::net::TcpStream::connect(fatal_addr).await.is_err());

            fatal_owned.release_guard.release();
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut abort_fut)
                .await
                .expect("fatal early-startup abort must finish after blocking task drains")
        };
        assert!(fatal_err.to_string().contains("corrupt canonical model"));
        assert!(fatal_owned.blocking_finished.load(Ordering::Acquire));
        assert!(fatal_runtime_tasks.is_empty());

        let dirty_admission = arc_node::native_inference::NativeRequestAdmission::new(false);
        let (dirty_shutdown_tx, mut dirty_shutdown_rx) = tokio::sync::watch::channel(false);
        let (dirty_bg_tx, _dirty_bg_rx) = tokio::sync::watch::channel(false);
        let (dirty_rt_tx, _dirty_rt_rx) = tokio::sync::watch::channel(false);
        let mut dirty_runtime_tasks = vec![tokio::spawn(async move {
            if !*dirty_shutdown_rx.borrow_and_update() {
                let _ = dirty_shutdown_rx.changed().await;
            }
            panic!("simulated early startup watcher panic");
        })];
        let dirty_receipt_id =
            arm_test_desktop_shutdown_receipt(&temp.path().join("receipt-dirty"));
        let dirty_receipt_check = dirty_receipt_id.clone();
        let dirty_receipt = std::sync::Mutex::new(Some(dirty_receipt_id));

        let dirty_cancel_err = complete_early_startup_cancellation(
            None,
            state.as_ref(),
            &dirty_admission,
            &shutdown_requested,
            &dirty_shutdown_tx,
            &dirty_bg_tx,
            &dirty_rt_tx,
            &mut dirty_runtime_tasks,
            &dirty_receipt,
            arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
        )
        .await
        .expect_err("panicked owned runtime task must block clean cancellation and receipt");
        assert!(
            dirty_cancel_err
                .to_string()
                .contains("startup watcher task failed to join")
        );
        assert!(dirty_runtime_tasks.is_empty());
        assert!(dirty_receipt.lock().unwrap().is_some());
        assert!(
            !arc_crypto::secret_file::validate_desktop_shutdown_ack(
                &dirty_receipt_check.data_dir,
                &dirty_receipt_check.expected_token,
                &dirty_receipt_check.nonce,
                &dirty_receipt_check.executable,
                &dirty_receipt_check.genesis,
            )
            .unwrap()
        );

        let (panic_fatal_tx, mut panic_fatal_rx) = tokio::sync::watch::channel(false);
        let (panic_bg_tx, _panic_bg_rx) = tokio::sync::watch::channel(false);
        let (panic_rt_tx, _panic_rt_rx) = tokio::sync::watch::channel(false);
        let mut panic_fatal_tasks = vec![tokio::spawn(async move {
            if !*panic_fatal_rx.borrow_and_update() {
                let _ = panic_fatal_rx.changed().await;
            }
            panic!("simulated fatal abort watcher panic");
        })];
        let combined_err = abort_early_startup_with_error(
            anyhow::anyhow!("corrupt canonical model"),
            None,
            None,
            state.as_ref(),
            &dirty_admission,
            &panic_fatal_tx,
            &panic_bg_tx,
            &panic_rt_tx,
            &mut panic_fatal_tasks,
            arc_node::worker_startup::STARTUP_SHUTDOWN_DRAIN_TIMEOUT,
        )
        .await;
        assert!(combined_err.to_string().contains("corrupt canonical model"));
        assert!(
            combined_err
                .to_string()
                .contains("early startup cleanup failed")
        );
        assert!(
            combined_err
                .to_string()
                .contains("startup watcher task failed to join")
        );
        assert!(panic_fatal_tasks.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arc_consensus::{ConsensusEngine, DagBlock, STAKE_ARC, Validator, ValidatorSet};
    use serde_json::json;

    include!("recovery_peer_replay_tests.rs");

    #[test]
    fn community_worker_batched_prefill_respects_opt_out_and_validator_role() {
        for setting in [None, Some("1"), Some(""), Some("other")] {
            assert!(community_worker_batched_prefill_default(0, setting));
            assert!(!community_worker_batched_prefill_default(1, setting));
        }
        assert!(!community_worker_batched_prefill_default(0, Some("0")));
        assert!(!community_worker_batched_prefill_default(1, Some("0")));
    }

    #[test]
    fn community_registration_name_is_a_nickname_or_public_key_hash_never_a_hostname() {
        let keypair = arc_crypto::KeyPair::generate_ed25519();
        let worker_id = format!("0x{}", keypair.address().to_hex());
        let default_name = format!("node-{}", &keypair.address().to_hex()[..8]);

        assert_eq!(
            community_registration_name(&worker_id, None),
            (default_name.clone(), None)
        );
        assert_eq!(
            community_registration_name(&worker_id, Some("   ")),
            (default_name.clone(), None)
        );

        assert_eq!(
            community_registration_name(&worker_id, Some(" basement rig 2 ")),
            ("basement rig 2".to_string(), None)
        );
        assert_eq!(
            community_registration_name(
                &worker_id,
                Some("github-linux-x86_64-community-verification")
            ),
            (
                "github-linux-x86_64-community-verification".to_string(),
                None
            )
        );

        for rejected in [
            "Adas-MacBook-Pro.local",
            "Adas-MacBook-Pro",
            "DESKTOP-1A2B3C4",
            "ada (Adas-MacBook-Pro.local)",
            "<b>ada</b>",
            "node-00000000",
        ] {
            let (name, reason) = community_registration_name(&worker_id, Some(rejected));
            assert_eq!(name, default_name, "{rejected} must not be published");
            assert!(
                reason.is_some(),
                "{rejected} must explain why it was refused"
            );
        }

        let explicit_default = community_registration_name(&worker_id, Some(&*default_name));
        assert_eq!(explicit_default, (default_name, None));
    }

    #[test]
    fn community_audience_accepts_live_0x_prefixed_network_info() {
        let validator = "44".repeat(32);
        let domain = "3b".repeat(32);
        let live = json!({
            "validator_address": format!("0x{validator}"),
            "transaction_domain": format!("0x{domain}"),
            "recovery_active": true,
        });
        let (target, bound_domain) = community_audience_from_network_info(&live).unwrap();
        assert_eq!(target, Hash256::from_hex(&validator).unwrap());
        assert_eq!(bound_domain, Some(Hash256::from_hex(&domain).unwrap()));

        let bare = json!({"validator_address": validator, "recovery_active": false});
        assert_eq!(community_audience_from_network_info(&bare).unwrap().1, None);

        let recovery_without_domain =
            json!({"validator_address": validator, "recovery_active": true});
        assert!(community_audience_from_network_info(&recovery_without_domain).is_err());
        assert!(community_audience_from_network_info(&json!({"recovery_active": false})).is_err());
        assert!(
            community_audience_from_network_info(&json!({
                "validator_address": "0xnot-hex",
                "recovery_active": false,
            }))
            .is_err()
        );
    }

    #[test]
    fn startup_selects_recovery_certificate_domain_without_first_binding_genesis() {
        let address = hash_bytes(b"startup-domain-validator");
        let set = ValidatorSet::new(vec![Validator::new(address, STAKE_ARC, 0).unwrap()], 7);
        let genesis = hash_bytes(b"startup-genesis");
        let recovery = arc_consensus::ConsensusDomain::new(hash_bytes(b"startup-recovery"), 2, 9);
        let engine = ConsensusEngine::new(set.clone(), address);
        install_startup_consensus_domains(&engine, genesis, Some(recovery)).unwrap();
        assert_eq!(engine.consensus_domain(), Some(recovery));
        assert_eq!(engine.certificate_domain(), Some(recovery));

        let from_genesis = ConsensusEngine::new(set, address);
        install_startup_consensus_domains(&from_genesis, genesis, None).unwrap();
        assert_eq!(from_genesis.consensus_domain(), None);
        assert_eq!(
            from_genesis.certificate_domain(),
            Some(arc_consensus::ConsensusDomain::new(genesis, 0, 7))
        );
    }

    #[test]
    fn community_verify_profiles_are_legacy_only_unless_requested() {
        let default = Cli::try_parse_from(["arc-node"]).unwrap();
        assert_eq!(default.community_verify_profiles, "legacy-split-half");
        assert_eq!(
            rpc::CommunityVerifyProfiles::parse(&default.community_verify_profiles).unwrap(),
            rpc::CommunityVerifyProfiles::default()
        );
        let both = Cli::try_parse_from([
            "arc-node",
            "--community-verify-profiles",
            "legacy-split-half,rope-interleaved-v1",
        ])
        .unwrap();
        assert!(
            rpc::CommunityVerifyProfiles::parse(&both.community_verify_profiles)
                .unwrap()
                .interleaved_rope()
        );
    }

    #[test]
    fn native_assignment_policy_command_is_offline_and_matches_runtime_configuration() {
        let parsed = Cli::try_parse_from(["arc-node", "native-assignment-policy"]).unwrap();
        assert!(matches!(
            parsed.operator_command,
            Some(OperatorCommand::NativeAssignmentPolicy {
                row_workers: None,
                low_residency: false
            })
        ));
        assert!(!parsed.native_inference_runtime);
        assert!(
            Cli::try_parse_from(["arc-node", "native-assignment-policy", "--low-residency"])
                .is_err()
        );
        let local = native_assignment_policy_report(None, false).unwrap();
        assert_eq!(
            local["assignment_hash"],
            arc_node::native_inference::local_canonical_assignment_hash().to_hex()
        );
        assert_eq!(local["qualified"], false);
        assert!(native_assignment_policy_report(None, true).is_err());
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/operations/row-cohort.example.json");
        let parsed = Cli::try_parse_from([
            "arc-node",
            "native-assignment-policy",
            "--row-workers",
            path.to_str().unwrap(),
            "--low-residency",
        ])
        .unwrap();
        assert!(matches!(
            parsed.operator_command,
            Some(OperatorCommand::NativeAssignmentPolicy {
                row_workers: Some(_),
                low_residency: true
            })
        ));
        assert!(!parsed.native_inference_runtime);
        let cfg = arc_node::row_cohort::RowCohortConfig::load(&path).unwrap();
        let report = native_assignment_policy_report(Some(&path), true).unwrap();
        assert_eq!(
            report["assignment_hash"],
            cfg.assignment_hash(true).to_hex()
        );
        assert_eq!(report["assignment_certificate_version"], 2);
        assert_eq!(report["qualified"], false);
        assert_ne!(report["assignment_hash"], local["assignment_hash"]);
        assert!(
            native_assignment_policy_report(
                Some(std::path::Path::new("/nonexistent/row-policy.json")),
                true
            )
            .is_err()
        );
    }

    #[test]
    fn native_request_opt_in_is_default_closed_and_requires_runtime_before_state_open() {
        assert!(
            !Cli::try_parse_from(["arc-node"])
                .unwrap()
                .enable_native_inference_requests
        );
        assert!(Cli::try_parse_from(["arc-node", "--enable-native-inference-requests"]).is_err());
        let configured = Cli::try_parse_from([
            "arc-node",
            "--enable-native-inference-requests",
            "--native-inference-runtime",
            "--native-inference-activation",
            "/not-opened/context.json",
        ])
        .unwrap();
        assert!(configured.enable_native_inference_requests);
    }

    #[test]
    fn community_release_on_verification_is_off_unless_requested() {
        assert!(
            !Cli::try_parse_from(["arc-node"])
                .unwrap()
                .community_release_on_verification
        );
        assert!(
            Cli::try_parse_from(["arc-node", "--community-release-on-verification"])
                .unwrap()
                .community_release_on_verification
        );
    }

    #[test]
    fn legacy_v3_wire_is_explicit_and_conflicts_with_native_activation() {
        assert!(!Cli::try_parse_from(["arc-node"]).unwrap().legacy_v3_wire);
        assert!(
            Cli::try_parse_from(["arc-node", "--legacy-v3-wire"])
                .unwrap()
                .legacy_v3_wire
        );
        for option in ["--native-inference-activation", "--recovery-checkpoint"] {
            let error = Cli::try_parse_from([
                "arc-node",
                "--legacy-v3-wire",
                option,
                "/not-opened/config.json",
            ])
            .err()
            .expect("legacy wire mode must reject activation/import before opening a file");
            assert_eq!(error.kind(), clap::error::ErrorKind::ArgumentConflict);
        }
        assert!(
            Cli::try_parse_from([
                "arc-node",
                "--legacy-v3-wire",
                "--native-inference-runtime",
                "--native-inference-activation",
                "/not-opened/config.json",
            ])
            .is_err()
        );
    }

    #[test]
    fn legacy_v3_wire_refuses_native_or_non_v3_recovered_state() {
        validate_legacy_v3_wire_state(3, false, false).unwrap();
        for (major, native, migration) in [
            (0, false, false),
            (2, false, false),
            (4, false, false),
            (3, true, false),
            (3, true, true),
            (3, false, true),
        ] {
            assert!(validate_legacy_v3_wire_state(major, native, migration).is_err());
        }
    }

    #[test]
    fn printing_a_migration_record_requires_its_config_and_its_height() {
        Cli::command().debug_assert();

        assert!(
            Cli::try_parse_from(["arc-node", "--print-migration-record"]).is_err(),
            "no activation config and no height"
        );
        assert!(
            Cli::try_parse_from([
                "arc-node",
                "--print-migration-record",
                "--native-inference-activation",
                "/tmp/activation.json",
            ])
            .is_err(),
            "a record without a coordinated height authorises nothing"
        );
        assert!(
            Cli::try_parse_from([
                "arc-node",
                "--print-migration-record",
                "--migration-activation-height",
                "1570000",
            ])
            .is_err(),
            "a height with no binding to commit to"
        );
        let cli = Cli::try_parse_from([
            "arc-node",
            "--print-migration-record",
            "--native-inference-activation",
            "/tmp/activation.json",
            "--migration-activation-height",
            "1570000",
        ])
        .expect("both inputs present");
        assert!(cli.print_migration_record);
        assert_eq!(cli.migration_activation_height, Some(1_570_000));
        let plain = Cli::try_parse_from(["arc-node"]).expect("no flags is still valid");
        assert!(!plain.print_migration_record);
        assert_eq!(plain.migration_activation_height, None);
    }

    #[test]
    fn inspect_legacy_block_cli_requires_every_input_root_and_explicit_wal_policy() {
        let hash = "a".repeat(64);
        let cli = Cli::try_parse_from([
            "arc-node",
            "recovery",
            "inspect-legacy-block",
            "--data-dir",
            "/legacy",
            "--snapshot",
            "/legacy.snapshot",
            "--genesis",
            "/sealed/genesis.toml",
            "--legacy-validator-set",
            "/sealed/legacy.json",
            "--height",
            "7",
            "--expected-state-wal-sha256",
            &hash,
            "--expected-snapshot-sha256",
            &hash,
            "--expected-genesis-sha256",
            &hash,
            "--expected-legacy-validator-set-sha256",
            &hash,
            "--allow-unbound-legacy-wal",
        ])
        .expect("fully pinned offline block inspection should parse");
        let Some(OperatorCommand::Recovery {
            command:
                RecoveryCommand::InspectLegacyBlock {
                    height,
                    allow_unbound_legacy_wal,
                    ..
                },
        }) = cli.operator_command
        else {
            panic!("wrong operator command parsed")
        };
        assert_eq!(height, 7);
        assert!(allow_unbound_legacy_wal);

        assert!(
            Cli::try_parse_from([
                "arc-node",
                "recovery",
                "inspect-legacy-block",
                "--data-dir",
                "/legacy",
                "--snapshot",
                "/legacy.snapshot",
                "--genesis",
                "/sealed/genesis.toml",
                "--legacy-validator-set",
                "/sealed/legacy.json",
                "--height",
                "7",
            ])
            .is_err(),
            "floating recovery inputs must not parse"
        );
    }

    #[test]
    fn inspect_legacy_dag_round_cli_requires_an_explicit_directory() {
        let cli = Cli::try_parse_from([
            "arc-node",
            "recovery",
            "inspect-legacy-dag-round",
            "--dag-wal-dir",
            "/stopped/arc-data/dag-wal",
        ])
        .expect("stopped legacy DAG inspection should parse");
        let Some(OperatorCommand::Recovery {
            command: RecoveryCommand::InspectLegacyDagRound { dag_wal_dir },
        }) = cli.operator_command
        else {
            panic!("wrong operator command parsed")
        };
        assert_eq!(dag_wal_dir, "/stopped/arc-data/dag-wal");
        assert!(
            Cli::try_parse_from(["arc-node", "recovery", "inspect-legacy-dag-round"]).is_err(),
            "a floating legacy DAG namespace must not parse"
        );
    }

    #[test]
    fn legacy_dag_round_inspection_root_is_reproducible_from_embedded_namespace() {
        use sha2::{Digest, Sha256};

        let dag_wal = std::env::temp_dir().join(format!(
            "arc-legacy-dag-inspection-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&dag_wal).unwrap();
        {
            let writer = arc_state::WalWriter::with_segments(&dag_wal, 1024).unwrap();
            for round in 1..=64 {
                writer.append(arc_state::WalOp::Checkpoint(Hash256::ZERO), round);
            }
            writer.sync().unwrap();
        }

        let value = build_legacy_dag_round_inspection(dag_wal.to_str().unwrap()).unwrap();
        assert_eq!(value["status"], "VERIFIED_STOPPED_DAG_CURSOR");
        assert_eq!(value["source_consensus_round"], 64);
        let namespace_bytes = serde_json::to_vec(&value["namespace"]).unwrap();
        assert_eq!(
            value["namespace_sha256"],
            hex::encode(Sha256::digest(namespace_bytes))
        );
        assert_eq!(
            value["namespace"]["inspected_tail"]
                .as_array()
                .unwrap()
                .len(),
            value["inspected_segment_count"].as_u64().unwrap() as usize
        );

        std::fs::remove_dir_all(dag_wal).unwrap();
    }

    #[test]
    fn capture_legacy_source_cli_requires_fixed_output_and_every_static_input_root() {
        let hash = "a".repeat(64);
        let cli = Cli::try_parse_from([
            "arc-node",
            "recovery",
            "capture-legacy-source",
            "--data-dir",
            "/legacy",
            "--snapshot",
            "/attempt/live.snapshot.lz4",
            "--genesis",
            "/sealed/genesis.toml",
            "--legacy-validator-set",
            "/sealed/legacy.json",
            "--output-data-dir",
            "/attempt/fixed",
            "--expected-snapshot-sha256",
            &hash,
            "--expected-genesis-sha256",
            &hash,
            "--expected-legacy-validator-set-sha256",
            &hash,
            "--allow-unbound-legacy-wal",
        ])
        .expect("fully pinned live source capture should parse");
        let Some(OperatorCommand::Recovery {
            command:
                RecoveryCommand::CaptureLegacySource {
                    output_data_dir,
                    allow_unbound_legacy_wal,
                    durable_wal_boundary_plan,
                    expected_durable_wal_boundary_plan_sha256,
                    ..
                },
        }) = cli.operator_command
        else {
            panic!("wrong operator command parsed")
        };
        assert_eq!(output_data_dir, "/attempt/fixed");
        assert!(allow_unbound_legacy_wal);
        assert!(durable_wal_boundary_plan.is_none());
        assert!(expected_durable_wal_boundary_plan_sha256.is_none());

        assert!(
            Cli::try_parse_from([
                "arc-node",
                "recovery",
                "capture-legacy-source",
                "--data-dir",
                "/legacy",
                "--snapshot",
                "/attempt/live.snapshot.lz4",
                "--genesis",
                "/sealed/genesis.toml",
                "--legacy-validator-set",
                "/sealed/legacy.json",
                "--output-data-dir",
                "/attempt/fixed",
            ])
            .is_err(),
            "floating static capture inputs must not parse"
        );
    }

    #[test]
    fn durable_wal_capture_cli_requires_a_paired_content_addressed_plan() {
        let hash = "a".repeat(64);
        let base = [
            "arc-node",
            "recovery",
            "capture-legacy-source",
            "--data-dir",
            "/legacy",
            "--snapshot",
            "/attempt/live.snapshot.lz4",
            "--genesis",
            "/sealed/genesis.toml",
            "--legacy-validator-set",
            "/sealed/legacy.json",
            "--output-data-dir",
            "/attempt/fixed",
            "--expected-snapshot-sha256",
            hash.as_str(),
            "--expected-genesis-sha256",
            hash.as_str(),
            "--expected-legacy-validator-set-sha256",
            hash.as_str(),
        ];
        let mut complete = base.to_vec();
        complete.extend([
            "--durable-wal-boundary-plan",
            "/sealed/durable-wal-boundary-sgp.json",
            "--expected-durable-wal-boundary-plan-sha256",
            hash.as_str(),
        ]);
        let cli = Cli::try_parse_from(complete).expect("paired durable-WAL pins should parse");
        let Some(OperatorCommand::Recovery {
            command:
                RecoveryCommand::CaptureLegacySource {
                    durable_wal_boundary_plan,
                    expected_durable_wal_boundary_plan_sha256,
                    ..
                },
        }) = cli.operator_command
        else {
            panic!("wrong operator command parsed")
        };
        assert_eq!(
            durable_wal_boundary_plan.as_deref(),
            Some("/sealed/durable-wal-boundary-sgp.json")
        );
        assert_eq!(
            expected_durable_wal_boundary_plan_sha256.as_deref(),
            Some(hash.as_str())
        );

        let mut missing_hash = base.to_vec();
        missing_hash.extend([
            "--durable-wal-boundary-plan",
            "/sealed/durable-wal-boundary-sgp.json",
        ]);
        assert!(Cli::try_parse_from(missing_hash).is_err());

        let mut missing_plan = base.to_vec();
        missing_plan.extend(["--expected-durable-wal-boundary-plan-sha256", hash.as_str()]);
        assert!(Cli::try_parse_from(missing_plan).is_err());
    }

    #[test]
    fn canonical_sgp_durable_wal_plan_has_the_frozen_parser_contract() {
        let plan_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/recovery/durable-wal-boundary-sgp.json")
            .canonicalize()
            .unwrap();
        let (plan, input, expectation) = load_legacy_durable_wal_boundary_plan(
            &plan_path,
            "8f80124441dce087a74cbb8dd4febc066731d8b3921043ea091fcf33117eda82",
        )
        .expect("the canonical SGP exception plan must remain content-addressed and parseable");
        assert_eq!(input.size, 1_421);
        assert_eq!(plan.node, "sgp");
        assert_eq!(plan.source_wal.size, 53_342_777);
        assert_eq!(plan.source_snapshot.size, 752_568);
        assert!(expectation.is_none());
        let recovery_snapshot = plan.recovery_snapshot.as_ref().unwrap();
        assert_eq!(recovery_snapshot.height, 97_591);
        assert_eq!(recovery_snapshot.size, 751_260);
        assert_eq!(
            recovery_snapshot.state_root,
            "55790e3c1fcef9b064d0fe27bc28bc6c3cbd51324705d8a86508237265ff494a"
        );
        assert!(
            load_legacy_durable_wal_boundary_plan(&plan_path, &"0".repeat(64))
                .unwrap_err()
                .to_string()
                .contains("differs from the exact pin")
        );
        let mut value = serde_json::to_value(plan).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("unexpected".into(), serde_json::Value::Bool(true));
        assert!(serde_json::from_value::<LegacyDurableWalBoundaryPlan>(value).is_err());
    }

    #[test]
    fn replay_derived_snapshot_is_canonical_and_carries_the_selected_sequence() {
        let first = hash_bytes(b"durable-derived-first");
        let second = hash_bytes(b"durable-derived-second");
        let state = StateDB::with_genesis(&[(second, 2), (first, 1)]);
        let path = std::env::temp_dir().join(format!(
            "arc-durable-derived-snapshot-{}.lz4",
            uuid::Uuid::new_v4()
        ));
        let fixed = recovery_write_replay_derived_snapshot_create_new(&state, 42, &path).unwrap();
        let snapshot = arc_state::wal::Snapshot::read_from(&path).unwrap();
        assert_eq!(snapshot.block_height, state.height());
        assert_eq!(snapshot.state_root, state.get_state_root());
        assert_eq!(snapshot.wal_sequence, 42);
        assert!(
            snapshot
                .accounts
                .windows(2)
                .all(|pair| pair[0].0.0 < pair[1].0.0)
        );
        assert_eq!(fixed.size, std::fs::metadata(&path).unwrap().len());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn exact_legacy_inspection_selects_both_requested_tuples_and_rejects_absence() {
        let producer = hash_bytes(b"offline-inspection-producer");
        let state = StateDB::with_genesis(&[(producer, 1_000)]);
        let genesis = exact_legacy_inspection_block(&state, 0).unwrap();
        assert_eq!(genesis.header.height, 0);
        let (next, _) = state.execute_block(&[], producer).unwrap();
        let public = exact_legacy_inspection_block(&state, next.header.height).unwrap();
        let authenticated = exact_legacy_inspection_block(&state, next.header.height).unwrap();
        assert_eq!(public.hash, authenticated.hash);
        assert!(exact_legacy_inspection_block(&state, next.header.height + 1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn recovery_input_hashing_rejects_symlinks_hardlinks_and_same_byte_replacement() {
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!(
            "arc-recovery-input-identity-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("input");
        std::fs::write(&path, b"same bytes").unwrap();
        let first = recovery_read_only_input(&path, "test input").unwrap();

        let link = root.join("input.link");
        symlink(&path, &link).unwrap();
        assert!(recovery_read_only_input(&link, "symlink input").is_err());

        let hardlink = root.join("input.hardlink");
        std::fs::hard_link(&path, &hardlink).unwrap();
        assert!(recovery_read_only_input(&path, "hardlinked input").is_err());
        std::fs::remove_file(&hardlink).unwrap();

        let displaced = root.join("input.old");
        std::fs::rename(&path, &displaced).unwrap();
        std::fs::write(&path, b"same bytes").unwrap();
        let replacement = recovery_read_only_input(&path, "replacement input").unwrap();
        assert_eq!(first.sha256, replacement.sha256);
        assert_ne!(
            first, replacement,
            "same-byte inode replacement must be visible"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_shutdown_deadline_fires_only_after_a_full_stall() {
        let limit = std::time::Duration::from_secs(60);
        let start = Instant::now();
        let mut watch = ShutdownStallWatch::new(7, start, limit);
        for second in 1..=600_u64 {
            let now = start + std::time::Duration::from_secs(second);
            assert_eq!(watch.observe(7 + second, now), None, "second {second}");
        }
        let last_beat = start + std::time::Duration::from_secs(600);
        assert_eq!(
            watch.observe(607, last_beat + std::time::Duration::from_secs(59)),
            None
        );
        assert_eq!(
            watch.observe(607, last_beat + limit),
            Some(limit),
            "exits once the runtime has been silent for the whole limit"
        );
        let resumed = last_beat + limit + std::time::Duration::from_secs(1);
        assert_eq!(watch.observe(608, resumed), None);
        assert_eq!(
            watch.observe(608, resumed + std::time::Duration::from_secs(30)),
            None
        );
    }

    #[test]
    fn shutdown_exit_status_fails_closed_on_wal_barrier_error() {
        assert_eq!(shutdown_exit_code(&Ok(())), 0);
        assert_eq!(
            shutdown_exit_code(&Err(arc_state::StateError::PersistenceError(
                "fsync failed".to_string()
            ))),
            1
        );
    }

    #[test]
    fn clean_shutdown_exits_without_running_destructors() {
        const CHILD_ENV: &str = "ARC_TEST_CLEAN_SHUTDOWN_EXIT";
        if std::env::var_os(CHILD_ENV).is_some() {
            struct FailOnDrop;
            impl Drop for FailOnDrop {
                fn drop(&mut self) {
                    std::process::exit(99);
                }
            }

            std::thread::spawn(|| {
                let _guard = FailOnDrop;
                std::io::stdout()
                    .write_all(b"clean shutdown stdout")
                    .unwrap();
                std::io::stderr()
                    .write_all(b"clean shutdown stderr")
                    .unwrap();
                exit_after_clean_shutdown();
            })
            .join()
            .unwrap();
            panic!("clean shutdown returned to the parent thread");
        }

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::clean_shutdown_exits_without_running_destructors",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("clean shutdown stdout"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("clean shutdown stderr"));
    }

    #[test]
    fn shutdown_broadcast_is_two_phase_and_matches_the_managed_stop_budget() {
        let requested = std::sync::atomic::AtomicBool::new(false);
        let (http_tx, http_rx) = tokio::sync::watch::channel(false);
        let (background_tx, background_rx) = tokio::sync::watch::channel(false);
        let (runtime_tx, runtime_rx) = tokio::sync::watch::channel(false);

        broadcast_node_shutdown(&requested, &http_tx, &background_tx);

        assert!(requested.load(std::sync::atomic::Ordering::SeqCst));
        assert!(
            *http_rx.borrow(),
            "HTTP admission did not close at the signal edge"
        );
        assert!(
            *background_rx.borrow(),
            "background admission did not close at the signal edge"
        );
        assert!(
            !*runtime_rx.borrow(),
            "transport/consensus stopped before accepted HTTP handlers drained"
        );

        runtime_tx.send(true).unwrap();
        assert!(*runtime_rx.borrow());
        assert_eq!(
            rpc::PUBLIC_INFERENCE_REQUEST_TIMEOUT_SECS + COMMUNITY_SUBMIT_LATE_GRACE_SECS + 120,
            MANAGED_NODE_STOP_BUDGET_SECS
        );
        assert_eq!(MANAGED_NODE_STOP_BUDGET_SECS, 4_420);
    }

    #[test]
    fn explicit_ephemeral_p2p_port_is_loopback_only_for_community_canaries() {
        let p2p_port = 0;
        let benchmark_mode = false;
        let insecure_dev_validator_seed = false;
        let listen_ip = p2p_listen_ip(p2p_port, benchmark_mode, insecure_dev_validator_seed);
        let socket = std::net::UdpSocket::bind(SocketAddr::from((listen_ip, p2p_port))).unwrap();
        assert!(socket.local_addr().unwrap().ip().is_loopback());

        let public_default = p2p_listen_ip(9945, benchmark_mode, insecure_dev_validator_seed);
        assert!(public_default.is_unspecified());
    }

    fn write_test_desktop_shutdown_token(data_dir: &Path, token: &str) -> PathBuf {
        std::fs::create_dir_all(data_dir).unwrap();
        let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        arc_crypto::secret_file::secure_private_directory(&control_dir).unwrap();
        let path = control_dir.join(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
        let mut file = arc_crypto::secret_file::create_new_private(&path).unwrap();
        file.write_all(format!("{token}\n").as_bytes()).unwrap();
        file.sync_all().unwrap();
        drop(file);
        path
    }

    fn write_test_desktop_shutdown_request(path: &Path, pid: u32, token: &str, nonce: &[u8; 32]) {
        let mut file = arc_crypto::secret_file::create_new_private(path).unwrap();
        file.write_all(
            format!(
                "{DESKTOP_SHUTDOWN_REQUEST_SCHEMA}\npid={pid}\ntoken={token}\nnonce={}\n",
                hex::encode(nonce)
            )
            .as_bytes(),
        )
        .unwrap();
        file.sync_all().unwrap();
    }

    #[tokio::test]
    async fn desktop_shutdown_file_requires_the_exact_private_capability() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-desktop-shutdown-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let token = "42".repeat(32);
        let token_file = write_test_desktop_shutdown_token(&data_dir, &token);
        let genesis = data_dir.join("genesis.toml");
        std::fs::write(&genesis, b"chain_id = \"receipt-test\"\n").unwrap();
        let executable = std::env::current_exe().unwrap();
        let token_bytes = [0x42u8; 32];
        let arm = arc_crypto::secret_file::arm_desktop_shutdown_receipt(
            &data_dir,
            &token_bytes,
            &executable,
            &genesis,
        )
        .unwrap();
        let control =
            prepare_desktop_shutdown_control(&data_dir, Some(&token_file), Some(&genesis))
                .unwrap()
                .unwrap();
        assert!(constant_time_token_eq(
            &control.expected_token,
            &control.expected_token
        ));
        let mut different = control.expected_token;
        different[31] ^= 1;
        assert!(!constant_time_token_eq(&control.expected_token, &different));

        write_test_desktop_shutdown_request(
            &control.request_file,
            std::process::id(),
            &"43".repeat(32),
            &arm.nonce,
        );
        assert!(take_authenticated_desktop_shutdown_request(&control).is_err());
        assert!(!control.request_file.exists());

        let mut torn = arc_crypto::secret_file::create_new_private(&control.request_file).unwrap();
        torn.write_all(b"arc.desktop.shutdown.v1\npid=").unwrap();
        torn.sync_all().unwrap();
        drop(torn);
        assert!(take_authenticated_desktop_shutdown_request(&control).is_err());
        assert!(!control.request_file.exists());

        write_test_desktop_shutdown_request(
            &control.request_file,
            std::process::id().wrapping_add(1),
            &token,
            &arm.nonce,
        );
        assert!(
            take_authenticated_desktop_shutdown_request(&control)
                .unwrap()
                .is_none()
        );
        assert!(!control.request_file.exists());

        let mut wrong_nonce = arm.nonce;
        wrong_nonce[31] ^= 1;
        write_test_desktop_shutdown_request(
            &control.request_file,
            std::process::id(),
            &token,
            &wrong_nonce,
        );
        assert!(take_authenticated_desktop_shutdown_request(&control).is_err());
        assert!(!control.request_file.exists());

        write_test_desktop_shutdown_request(
            &control.request_file,
            std::process::id(),
            &token,
            &arm.nonce,
        );
        let (_http_tx, http_rx) = tokio::sync::watch::channel(false);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                wait_for_authenticated_desktop_shutdown(control, http_rx),
            )
            .await
            .expect("authenticated shutdown watcher timed out")
            .is_some()
        );

        let outside = data_dir.with_extension("outside-token");
        std::fs::write(&outside, format!("{token}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(
            prepare_desktop_shutdown_control(&data_dir, Some(&outside), Some(&genesis)).is_err(),
            "a token outside the locked data directory became a shutdown capability"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(
                prepare_desktop_shutdown_control(&data_dir, Some(&token_file), Some(&genesis))
                    .is_err(),
                "a group/world-readable shutdown token was accepted"
            );
        }
        std::fs::remove_file(outside).unwrap();
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn startup_shutdown_gate_skips_later_stages_and_syncs_open_state() {
        let requested = std::sync::atomic::AtomicBool::new(false);
        let receipt = std::sync::Mutex::new(None);
        assert!(!complete_startup_shutdown_if_requested(&requested, None, &receipt).unwrap());
        requested.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(complete_startup_shutdown_if_requested(&requested, None, &receipt).unwrap());

        let state = StateDB::new();
        assert!(
            complete_startup_shutdown_if_requested(&requested, Some(&state), &receipt).unwrap()
        );
    }

    #[tokio::test]
    async fn late_background_work_is_rejected_while_preexisting_work_drains() {
        let requested = std::sync::atomic::AtomicBool::new(false);
        let (http_tx, http_rx) = tokio::sync::watch::channel(false);
        let (background_tx, background_rx) = tokio::sync::watch::channel(false);
        let (runtime_tx, runtime_rx) = tokio::sync::watch::channel(false);
        let (late_work_tx, late_work_rx) = tokio::sync::oneshot::channel::<()>();
        let (existing_started_tx, existing_started_rx) = tokio::sync::oneshot::channel::<()>();
        let (existing_finish_tx, existing_finish_rx) = tokio::sync::oneshot::channel::<()>();
        let late_work_admitted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let admitted = late_work_admitted.clone();

        let mut background_task = tokio::spawn(async move {
            let mut children = tokio::task::JoinSet::new();
            children.spawn(async move {
                let _ = existing_started_tx.send(());
                let _ = existing_finish_rx.await;
            });
            let mut shutdown = Some(background_rx);
            tokio::select! {
                biased;
                _ = wait_for_optional_runtime_shutdown(&mut shutdown) => {}
                _ = late_work_rx => {
                    admitted.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            while children.join_next().await.is_some() {}
        });
        existing_started_rx.await.unwrap();

        broadcast_node_shutdown(&requested, &http_tx, &background_tx);
        let _ = late_work_tx.send(());
        tokio::task::yield_now().await;
        assert!(!late_work_admitted.load(std::sync::atomic::Ordering::SeqCst));
        assert!(*http_rx.borrow());
        assert!(!*runtime_rx.borrow());
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut background_task,)
                .await
                .is_err(),
            "preexisting background work was abandoned instead of drained"
        );

        existing_finish_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), background_task)
            .await
            .expect("preexisting background work did not join")
            .unwrap();
        assert!(
            !*runtime_rx.borrow(),
            "transport/consensus closed before the modeled HTTP drain completed"
        );
        runtime_tx.send(true).unwrap();
        assert!(*runtime_rx.borrow());
    }

    #[test]
    fn protocol_v3_keeps_consensus_but_disables_the_legacy_tier1_worker() {
        assert_eq!(
            node_runtime_roles(true, 2),
            NodeRuntimeRoles {
                chain_participation: true,
                tier1_background_inference: true,
            }
        );
        assert_eq!(
            node_runtime_roles(true, 3),
            NodeRuntimeRoles {
                chain_participation: true,
                tier1_background_inference: false,
            },
            "protocol v3 must keep P2P/consensus live while paid Tier-1 inference is dark"
        );
        assert_eq!(
            node_runtime_roles(false, 2),
            NodeRuntimeRoles {
                chain_participation: false,
                tier1_background_inference: false,
            }
        );
    }

    #[tokio::test]
    async fn signed_holder_populates_empty_coordinator_before_first_refresh_interval() {
        let holder_key = arc_crypto::KeyPair::generate_ed25519();
        let coordinator_key = arc_crypto::KeyPair::generate_ed25519();
        let model_id = hash_bytes(b"signed-holder-startup-model");
        let state = Arc::new(StateDB::new());
        state.seed_genesis_validators(&[
            (
                holder_key.address(),
                arc_state::StateDB::MIN_VALIDATOR_STAKE,
            ),
            (
                coordinator_key.address(),
                arc_state::StateDB::MIN_VALIDATOR_STAKE,
            ),
        ]);

        let holder_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let holder_addr = holder_listener.local_addr().unwrap();
        let holder_origin = format!("http://{holder_addr}");
        let holder_address = holder_key.address();
        let holder_app = axum::Router::new()
            .route(
                "/network/info",
                axum::routing::get(move || async move {
                    axum::Json(json!({
                        "validator_address": format!("0x{}", holder_address.to_hex()),
                        "transaction_domain": serde_json::Value::Null,
                        "recovery_active": false,
                    }))
                }),
            )
            .route("/health", axum::routing::get(|| async { "ok" }));
        let holder_server = tokio::spawn(async move {
            axum::serve(holder_listener, holder_app).await.unwrap();
        });

        let reserved = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let coordinator_addr = reserved.local_addr().unwrap();
        drop(reserved);
        let coordinator_origin = format!("http://{coordinator_addr}");
        let (coordinator_shutdown_tx, coordinator_shutdown_rx) = tokio::sync::watch::channel(false);
        let coordinator_server = tokio::spawn({
            let coordinator_addr = coordinator_addr.to_string();
            let coordinator_key = coordinator_key.clone();
            let state = state.clone();
            let holder_origin = holder_origin.clone();
            async move {
                rpc::serve(
                    rpc::RpcListen::Tcp(coordinator_addr),
                    state,
                    Arc::new(Mempool::new(1_000)),
                    coordinator_key.address(),
                    Some(Arc::new(coordinator_key)),
                    arc_state::StateDB::MIN_VALIDATOR_STAKE,
                    Instant::now(),
                    Arc::new(AtomicU32::new(0)),
                    None,
                    None,
                    None,
                    Some(model_id),
                    None,
                    None,
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                    vec![holder_origin],
                    0,
                    rpc::ComputePool::default(),
                    None,
                    false,
                    None,
                    Arc::new(arc_node::native_inference::NativeRequestAdmission::default()),
                    Some(coordinator_shutdown_rx),
                    Arc::new(arc_net::transport::TransportWirePolicy::default()),
                    arc_node::twin::TwinConfig::default(),
                    false,
                    rpc::CommunityProfileServing::default(),
                    false,
                )
                .await
                .unwrap();
            }
        });
        let client = reqwest::Client::new();
        let mut ready = false;
        for _ in 0..100 {
            if client
                .get(format!("{coordinator_origin}/health"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success())
            {
                ready = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(ready, "coordinator RPC did not start");

        let startup_shard = rpc::ShardInfo {
            start_layer: 0,
            end_layer: 1,
            total_layers: 1,
            model_id: format!("0x{}", model_id.to_hex()),
            model_name: "signed-holder-startup-model".to_string(),
            execution_profile:
                arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE.to_string(),
            memory_mb: 1,
            full_model_mb: 1,
            socket_addr: holder_origin,
            node_name: "signed-holder".to_string(),
        };
        let broadcaster = tokio::spawn(run_signed_shard_announcement_loop(
            vec![startup_shard],
            vec![coordinator_origin.clone()],
            holder_key,
        ));

        let topology = tokio::time::timeout(
            std::time::Duration::from_secs(SHARD_ANNOUNCEMENT_INTERVAL_SECS),
            async {
                loop {
                    if let Ok(response) = client
                        .get(format!("{coordinator_origin}/shards"))
                        .send()
                        .await
                        && let Ok(body) = response.json::<serde_json::Value>().await
                        && body["shard_count"] == 1
                    {
                        break body;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
            },
        )
        .await
        .expect("signed holder did not populate coordinator before the first 15-second refresh");
        assert_eq!(
            topology["shards"][0]["execution_profile"],
            arc_inference::cached_integer_model::CANONICAL_REWARD_INFERENCE_PROFILE
        );
        assert_eq!(
            topology["shards"][0]["model_id"],
            format!("0x{}", model_id.to_hex())
        );

        broadcaster.abort();
        coordinator_shutdown_tx.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), coordinator_server)
            .await
            .expect("coordinator did not drain after its shutdown signal")
            .unwrap();
        holder_server.abort();
    }

    #[test]
    fn validator_http_audience_hash_accepts_one_prefix_and_rejects_malformed_mixed_prefixes() {
        let expected = hash_bytes(b"validator-http-audience");
        let bare = expected.to_hex();
        let prefixed = format!("0x{bare}");
        assert_eq!(
            parse_validator_http_audience_hash(&bare, "validator_address").unwrap(),
            expected
        );
        assert_eq!(
            parse_validator_http_audience_hash(&prefixed, "validator transaction_domain").unwrap(),
            expected
        );

        for malformed in [
            format!("0x{prefixed}"),
            format!("0X{bare}"),
            format!("0x0X{bare}"),
            format!(" {prefixed}"),
            format!("0x{}", &bare[..bare.len() - 1]),
        ] {
            assert!(
                parse_validator_http_audience_hash(&malformed, "validator_address").is_err(),
                "malformed or mixed-prefix audience was accepted: {malformed}"
            );
        }
    }

    #[cfg(not(feature = "benchmark-tools"))]
    #[test]
    fn default_cli_omits_benchmark_mutation_mode() {
        assert!(Cli::try_parse_from(["arc-node", "--benchmark"]).is_err());
    }

    #[cfg(feature = "benchmark-tools")]
    fn isolated_benchmark_cli() -> Cli {
        Cli::try_parse_from([
            "arc-node",
            "--benchmark",
            "--stake",
            "500000",
            "--insecure-dev-validator-seed",
            "--validator-seed",
            "isolated-benchmark-only",
        ])
        .unwrap()
    }

    #[cfg(feature = "benchmark-tools")]
    #[test]
    fn benchmark_runtime_accepts_only_numeric_loopback_devnet() {
        let cli = isolated_benchmark_cli();
        validate_benchmark_runtime(
            &cli,
            "127.0.0.1:9944",
            &["127.42.0.9:9945".to_string(), "[::1]:9946".to_string()],
            &[],
            500_000,
        )
        .unwrap();

        for rpc in ["localhost:9944", "0.0.0.0:9944", "140.82.16.112:9944"] {
            assert!(
                validate_benchmark_runtime(&cli, rpc, &[], &[], 500_000).is_err(),
                "unsafe benchmark RPC was accepted: {rpc}"
            );
        }
        for peer in ["localhost:9945", "0.0.0.0:9945", "140.82.16.112:9945"] {
            assert!(
                validate_benchmark_runtime(
                    &cli,
                    "127.0.0.1:9944",
                    &[peer.to_string()],
                    &[],
                    500_000,
                )
                .is_err(),
                "unsafe benchmark P2P peer was accepted: {peer}"
            );
        }
        assert!(
            validate_benchmark_runtime(
                &cli,
                "127.0.0.1:9944",
                &[],
                &["http://127.0.0.1:9090".to_string()],
                500_000,
            )
            .is_err(),
            "benchmark mode accepted an external RPC role"
        );

        let community_cli = Cli::try_parse_from([
            "arc-node",
            "--benchmark",
            "--stake",
            "500000",
            "--insecure-dev-validator-seed",
            "--validator-seed",
            "isolated-benchmark-only",
            "--community-mode",
        ])
        .unwrap();
        assert!(
            validate_benchmark_runtime(&community_cli, "127.0.0.1:9944", &[], &[], 500_000,)
                .is_err(),
            "benchmark mode accepted a community runtime"
        );
    }

    #[test]
    fn ephemeral_identity_is_only_available_to_strict_loopback_observers() {
        let observer = Cli::try_parse_from(["arc-node", "--stake", "0"]).unwrap();
        assert!(
            validate_identity_runtime(
                &observer,
                "127.0.0.1:9944",
                &["127.9.8.7:9945".to_string(), "[::1]:9946".to_string()],
                &[],
                false,
                false,
                0,
            )
            .unwrap()
        );

        for unsafe_rpc in ["localhost:9944", "0.0.0.0:9944", "140.82.16.112:9944"] {
            assert!(
                validate_identity_runtime(&observer, unsafe_rpc, &[], &[], false, false, 0,)
                    .is_err(),
                "ephemeral identity accepted unsafe RPC {unsafe_rpc}"
            );
        }
        for unsafe_peer in ["localhost:9945", "0.0.0.0:9945", "140.82.16.112:9945"] {
            assert!(
                validate_identity_runtime(
                    &observer,
                    "127.0.0.1:9944",
                    &[unsafe_peer.to_string()],
                    &[],
                    false,
                    false,
                    0,
                )
                .is_err(),
                "ephemeral identity accepted unsafe peer {unsafe_peer}"
            );
        }

        let community = Cli::try_parse_from(["arc-node", "--community-mode"]).unwrap();
        let error = validate_identity_runtime(
            &community,
            "127.0.0.1:9944",
            &[],
            &["https://validator.example".to_string()],
            false,
            false,
            0,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("persistent node identity"), "{error}");
        assert!(error.contains("preserve it across restarts"), "{error}");

        assert!(
            !validate_identity_runtime(
                &community,
                "0.0.0.0:9944",
                &["validator.example:9945".to_string()],
                &["https://validator.example".to_string()],
                true,
                false,
                0,
            )
            .unwrap(),
            "a configured persistent keyfile should disable ephemeral identity"
        );
    }

    #[test]
    fn insecure_seed_runtime_has_no_public_or_role_override() {
        let seed_cli = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--validator-seed",
            "disposable-local-only",
            "--insecure-dev-validator-seed",
        ])
        .unwrap();
        assert!(
            !validate_identity_runtime(
                &seed_cli,
                "[::1]:9944",
                &["127.0.0.1:9945".to_string()],
                &[],
                false,
                true,
                0,
            )
            .unwrap()
        );

        for (rpc, peers) in [
            ("localhost:9944", Vec::new()),
            ("0.0.0.0:9944", Vec::new()),
            ("127.0.0.1:9944", vec!["validator.example:9945".to_string()]),
        ] {
            assert!(
                validate_identity_runtime(&seed_cli, rpc, &peers, &[], false, true, 0).is_err(),
                "insecure seed accepted unsafe runtime RPC={rpc} peers={peers:?}"
            );
        }

        let community_seed = Cli::try_parse_from([
            "arc-node",
            "--community-mode",
            "--validator-seed",
            "disposable-local-only",
            "--insecure-dev-validator-seed",
        ])
        .unwrap();
        assert!(
            validate_identity_runtime(&community_seed, "127.0.0.1:9944", &[], &[], false, true, 0,)
                .is_err(),
            "insecure seed accepted a community mutation role"
        );

        let missing_flag = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--validator-seed",
            "disposable-local-only",
        ])
        .unwrap();
        assert!(
            validate_identity_runtime(&missing_flag, "127.0.0.1:9944", &[], &[], false, true, 0,)
                .is_err()
        );
    }

    #[test]
    fn community_context_helper_accepts_exact_boundary_and_rejects_plus_one() {
        assert_eq!(community_generation_required_positions(1, 3), Some(5));
        assert!(community_generation_fits_context(1, 3, 5));
        assert!(!community_generation_fits_context(1, 4, 5));
        assert_eq!(community_generation_required_positions(usize::MAX, 0), None);
    }

    #[test]
    fn community_submit_classifier_retries_only_transient_responses() {
        for status in [
            reqwest::StatusCode::REQUEST_TIMEOUT,
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            reqwest::StatusCode::BAD_GATEWAY,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            reqwest::StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert_eq!(
                community_submit_response_disposition(status, "transient"),
                CommunitySubmitResponseDisposition::Retry
            );
        }
        assert_eq!(
            community_submit_response_disposition(
                reqwest::StatusCode::CONFLICT,
                "an authenticated submit for this job is already being verified",
            ),
            CommunitySubmitResponseDisposition::Retry
        );
        assert_eq!(
            community_submit_response_disposition(
                reqwest::StatusCode::CONFLICT,
                r#"{"error":{"code":"submission_in_progress"}}"#,
            ),
            CommunitySubmitResponseDisposition::Retry
        );

        for status in [
            reqwest::StatusCode::BAD_REQUEST,
            reqwest::StatusCode::NOT_FOUND,
            reqwest::StatusCode::GONE,
            reqwest::StatusCode::UNPROCESSABLE_ENTITY,
        ] {
            assert_eq!(
                community_submit_response_disposition(status, "expired/not-found/invalid"),
                CommunitySubmitResponseDisposition::Rejected
            );
        }
        assert_eq!(
            community_submit_response_disposition(
                reqwest::StatusCode::CONFLICT,
                "job already submitted with different output semantics",
            ),
            CommunitySubmitResponseDisposition::Rejected
        );
        assert_eq!(
            community_submit_response_disposition(reqwest::StatusCode::OK, "not-json"),
            CommunitySubmitResponseDisposition::Accepted
        );
    }

    #[test]
    fn community_submit_window_uses_exact_expiry_and_public_outer_cap() {
        let submitted = 1_700_000_000_000i64;
        let now = submitted + 10_000;
        let exact_expiry = u64::try_from(submitted + 45_000).unwrap();
        assert_eq!(
            community_submit_window(submitted, exact_expiry, now).unwrap(),
            std::time::Duration::from_secs(35)
        );

        let beyond_public_cap = u64::try_from(submitted + 10_000_000).unwrap();
        assert_eq!(
            community_submit_window(submitted, beyond_public_cap, now).unwrap(),
            std::time::Duration::from_millis(
                (rpc::PUBLIC_INFERENCE_REQUEST_TIMEOUT_SECS + COMMUNITY_SUBMIT_LATE_GRACE_SECS)
                    * 1_000
                    - 10_000,
            )
        );
        assert!(community_submit_window(submitted, exact_expiry, submitted + 45_000).is_err());
        assert!(
            community_submit_window(
                submitted + (COMMUNITY_ASSIGNMENT_CLOCK_SKEW_SECS as i64 + 1) * 1_000,
                exact_expiry + 120_000,
                submitted,
            )
            .is_err()
        );
    }

    #[test]
    fn community_submit_backoff_is_exponential_jittered_and_capped() {
        let first_low = community_submit_backoff(0, 0);
        let first_high = community_submit_backoff(0, u64::MAX);
        assert!(first_low >= std::time::Duration::from_millis(125));
        assert!(first_high <= std::time::Duration::from_millis(250));

        let capped_low = community_submit_backoff(31, 0);
        let capped_high = community_submit_backoff(31, u64::MAX);
        assert!(capped_low >= std::time::Duration::from_millis(15_000));
        assert!(capped_high <= std::time::Duration::from_millis(30_000));
    }

    fn recovery_test_binding(domain: arc_consensus::ConsensusDomain) -> RecoveryDagBinding {
        RecoveryDagBinding {
            format_version: RECOVERY_DAG_BINDING_VERSION,
            manifest_hash: hash_bytes(b"manifest"),
            consensus_domain: domain,
            validator_set_commitment: hash_bytes(b"fixed-checkpoint-validator-set"),
            source_height: 900,
            transition_height: 901,
            source_consensus_round: 100,
            initial_consensus_round: 101,
        }
    }

    fn recovery_test_generation_binding(binding: &RecoveryDagBinding) -> GenerationDagBinding {
        GenerationDagBinding {
            recovery_manifest_hash: binding.manifest_hash,
            recovery_domain: binding.consensus_domain.domain_hash,
            validator_set_commitment: binding.validator_set_commitment,
        }
    }

    fn recovery_test_block(
        author: Hash256,
        round: u64,
        parents: Vec<Hash256>,
        domain: &arc_consensus::ConsensusDomain,
    ) -> DagBlock {
        let transactions = Vec::new();
        let ordering_commitment = DagBlock::compute_ordering_commitment(&transactions);
        let mut block = DagBlock {
            author,
            round,
            parents,
            transactions,
            timestamp: round,
            hash: Hash256::ZERO,
            signature: Vec::new(),
            ordering_commitment,
        };
        block.hash = block.compute_hash_in_domain(domain);
        block
    }

    fn recovery_test_engine(
        validators: &[Hash256],
        domain: &arc_consensus::ConsensusDomain,
    ) -> ConsensusEngine {
        let set = ValidatorSet::new(
            validators
                .iter()
                .enumerate()
                .map(|(index, address)| Validator::new(*address, STAKE_ARC, index as u16).unwrap())
                .collect(),
            1,
        );
        let engine = ConsensusEngine::new(set, validators[0]);
        engine.install_consensus_domain(*domain).unwrap();
        engine
    }

    #[test]
    fn sha256_streaming_matches_known_vector() {
        let test_dir =
            std::env::temp_dir().join(format!("arc-model-hash-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&test_dir).unwrap();
        let file = test_dir.join("model.gguf");
        std::fs::write(&file, b"abc").unwrap();

        assert_eq!(
            sha256_of(file.to_str().unwrap()).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );

        std::fs::remove_dir_all(&test_dir).unwrap();
    }

    #[test]
    fn automatic_model_discovery_skips_same_named_wrong_bytes() {
        let test_dir =
            std::env::temp_dir().join(format!("arc-model-discovery-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&test_dir).unwrap();
        let wrong = test_dir.join("llama2-7b.gguf");
        let exact = test_dir.join("llama-2-7b-chat.Q4_K_M.gguf");
        std::fs::write(&wrong, b"same size is not enough").unwrap();
        std::fs::write(&exact, b"canonical test artifact").unwrap();
        let exact_digest = sha256_of(exact.to_str().unwrap()).unwrap();

        let selected = discover_matching_model(
            vec![
                wrong.to_string_lossy().into_owned(),
                exact.to_string_lossy().into_owned(),
            ],
            &exact_digest,
        );
        assert_eq!(selected.as_deref(), exact.to_str());

        std::fs::remove_dir_all(&test_dir).unwrap();
    }

    #[test]
    fn automatic_model_source_is_immutable_and_digest_bound() {
        assert_eq!(DEFAULT_MODEL_SOURCES.len(), 1);
        assert!(
            DEFAULT_MODEL_SOURCES[0].contains("/resolve/191239b3e26b2882fb562ffccdd1cf0f65402adb/")
        );
        assert!(!DEFAULT_MODEL_SOURCES[0].contains("/resolve/main/"));
        assert_eq!(
            TESTNET_MODEL_SHA256,
            "08a5566d61d7cb6b420c3e4387a39e0078e1f2fe5f055f3a03887385304d4bfa"
        );
    }

    #[test]
    fn shipped_complete_genesis_keeps_stake_zero_community_worker_off_chain_transport() {
        let cli =
            Cli::try_parse_from(["arc-node", "--community", "--genesis", "genesis.toml"]).unwrap();
        let genesis: config::GenesisConfig =
            toml::from_str(include_str!("../../../genesis.toml")).unwrap();

        assert_eq!(cli.stake, 0);
        assert!(genesis.chain.validator_set_complete);
        assert!(!is_genesis_migration_observer(
            Some(&genesis),
            cli.stake,
            cli.insecure_dev_validator_seed,
        ));
        assert_eq!(genesis.validated_validator_set(false).unwrap().len(), 6);
        assert_ne!(genesis.network_hash(false).unwrap(), Hash256::ZERO);
        assert!(
            !chain_participation_allowed(cli.stake, false, cli.insecure_dev_validator_seed),
            "a stake-zero community worker must not start chain P2P or consensus"
        );
    }

    #[test]
    fn complete_genesis_keeps_stake_zero_community_worker_off_consensus_transport() {
        let cli = Cli::try_parse_from([
            "arc-node",
            "--community",
            "--community-rpc-url",
            "https://validator.example",
        ])
        .unwrap();
        let mut genesis: config::GenesisConfig =
            toml::from_str(include_str!("../../../genesis.toml")).unwrap();
        genesis.chain.validator_set_complete = true;
        let migration_observer = is_genesis_migration_observer(
            Some(&genesis),
            cli.stake,
            cli.insecure_dev_validator_seed,
        );
        assert!(
            !migration_observer,
            "the validator set is declared complete"
        );
        assert_eq!(cli.stake, 0);
        assert!(
            !chain_participation_allowed(
                cli.stake,
                migration_observer,
                cli.insecure_dev_validator_seed,
            ),
            "stake-zero workers must not start QUIC, gossip, or consensus"
        );
        assert!(
            !cli.no_community && !cli.community_rpc_urls.is_empty(),
            "outbound authenticated community HTTP remains enabled"
        );
        assert!(chain_participation_allowed(1, false, false));
        assert!(chain_participation_allowed(0, false, true));
    }

    #[test]
    fn cli_defaults_keep_unauthenticated_rpc_local_and_eth_disabled() {
        let cli = Cli::try_parse_from(["arc-node"]).unwrap();
        assert_eq!(cli.rpc, "127.0.0.1:9944");
        assert!(cli.rpc_unix.is_none());
        assert_eq!(cli.eth_rpc_port, 0);
        assert!(cli.community_rpc_urls.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn production_rpc_unix_listener_is_exclusive_and_archive_selects_exactly_one_transport() {
        let cli = Cli::try_parse_from(["arc-node", "--rpc-unix", "/run/arc/rpc.sock"])
            .expect("Unix RPC listener should not require the default TCP listener");
        assert_eq!(
            cli.rpc_unix.as_deref(),
            Some(std::path::Path::new("/run/arc/rpc.sock"))
        );
        assert!(
            Cli::try_parse_from([
                "arc-node",
                "--rpc",
                "127.0.0.1:9944",
                "--rpc-unix",
                "/run/arc/rpc.sock",
            ])
            .is_err(),
            "explicit TCP and Unix RPC listeners must conflict"
        );

        let required = [
            "archive",
            "serve",
            "--archive-manifest",
            "/sealed/ARCHIVE-MANIFEST.json",
            "--complete",
            "/sealed/COMPLETE.json",
            "--inventory",
            "/sealed/legacy-nyc.inventory",
            "--binding-index",
            "/sealed/binding.files.sha256",
            "--binding",
            "/sealed/binding.json",
            "--checkpoint",
            "/sealed/candidate.arcchkpt",
            "--expected-archive-manifest-sha256",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "--expected-complete-sha256",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "--node",
            "nyc",
        ];
        let mut unix_args = vec!["arc-node"];
        unix_args.extend(required);
        unix_args.extend(["--listen-unix", "/run/arc-archive/rpc.sock"]);
        assert!(Cli::try_parse_from(unix_args).is_ok());

        let mut missing_args = vec!["arc-node"];
        missing_args.extend(required);
        assert!(Cli::try_parse_from(missing_args).is_err());

        let mut both_args = vec!["arc-node"];
        both_args.extend(required);
        both_args.extend([
            "--listen",
            "127.0.0.1:9950",
            "--listen-unix",
            "/run/arc-archive/rpc.sock",
        ]);
        assert!(Cli::try_parse_from(both_args).is_err());
    }

    #[test]
    fn community_rpc_url_is_repeatable_and_separate_from_p2p() {
        let cli = Cli::try_parse_from([
            "arc-node",
            "--peers",
            "seed-p2p.example:9945",
            "--community-rpc-url",
            "https://seed-a.example",
            "--community-rpc-url",
            "https://seed-b.example:9443",
        ])
        .unwrap();
        assert_eq!(cli.peers, ["seed-p2p.example:9945"]);
        assert_eq!(
            cli.community_rpc_urls,
            [
                "https://seed-a.example".to_string(),
                "https://seed-b.example:9443".to_string(),
            ]
        );
    }

    #[test]
    fn desktop_lifecycle_nonce_cli_is_strict_early_and_capability_visible() {
        let encoded = "5a".repeat(32);
        let cli = Cli::try_parse_from([
            "arc-node",
            "--desktop-shutdown-token-file",
            "desktop-token",
            "--desktop-lifecycle-nonce",
            &encoded,
        ])
        .expect("the desktop's exact lowercase 32-byte nonce must parse");
        assert_eq!(cli.desktop_lifecycle_nonce, Some([0x5a; 32]));

        for invalid in [
            "5a".repeat(31),
            "5A".repeat(32),
            format!("{}g0", "5a".repeat(31)),
        ] {
            assert!(
                Cli::try_parse_from([
                    "arc-node",
                    "--desktop-shutdown-token-file",
                    "desktop-token",
                    "--desktop-lifecycle-nonce",
                    &invalid,
                ])
                .is_err(),
                "malformed desktop lifecycle nonce unexpectedly parsed: {invalid}"
            );
        }
        assert!(
            Cli::try_parse_from(["arc-node", "--desktop-lifecycle-nonce", encoded.as_str(),])
                .is_err(),
            "the namespace handoff must require the private shutdown capability"
        );
        assert!(
            Cli::command()
                .render_long_help()
                .to_string()
                .contains("--desktop-lifecycle-nonce"),
            "the desktop must be able to capability-probe the handoff flag before spawn"
        );
    }

    #[test]
    fn full_integer_worker_is_explicit_stake_zero_and_never_a_shard_holder() {
        let valid = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--model",
            "/models/llama2-7b.gguf",
            "--full-integer-worker",
            "--community-rpc-url",
            "https://seed.example",
        ])
        .unwrap();
        let origins = vec!["https://seed.example".to_string()];
        validate_full_integer_worker_role(&valid, 0, &origins).unwrap();
        assert!(valid.shard_ranges.is_empty());
        assert!(valid.shard_start.is_none());
        assert!(valid.shard_end.is_none());

        assert!(validate_full_integer_worker_role(&valid, 1, &origins).is_err());
        assert!(validate_full_integer_worker_role(&valid, 0, &[]).is_err());

        for incompatible in [
            "--tokenizer-only",
            "--enable-i16",
            "--no-community",
            "--auto-shard-join",
        ] {
            let cli = Cli::try_parse_from([
                "arc-node",
                "--stake",
                "0",
                "--model",
                "/models/llama2-7b.gguf",
                "--full-integer-worker",
                "--community-rpc-url",
                "https://seed.example",
                incompatible,
            ])
            .unwrap();
            assert!(
                validate_full_integer_worker_role(&cli, 0, &origins).is_err(),
                "{incompatible} must be rejected"
            );
        }

        let ranged = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--model",
            "/models/llama2-7b.gguf",
            "--full-integer-worker",
            "--community-rpc-url",
            "https://seed.example",
            "--shard-range",
            "0:32",
        ])
        .unwrap();
        assert!(validate_full_integer_worker_role(&ranged, 0, &origins).is_err());
    }

    #[test]
    fn recovery_operator_subcommands_have_stable_required_inputs() {
        let cli = Cli::try_parse_from([
            "arc-node",
            "recovery",
            "verify",
            "--checkpoint",
            "candidate.arcchkpt",
            "--genesis",
            "genesis.toml",
            "--approved-manifest-hash",
            &"11".repeat(32),
        ])
        .unwrap();
        let Some(OperatorCommand::Recovery {
            command:
                RecoveryCommand::Verify {
                    recovery_epoch,
                    validator_set_id,
                    ..
                },
        }) = cli.operator_command
        else {
            panic!("recovery verify command was not parsed")
        };
        assert_eq!(recovery_epoch, 1);
        assert_eq!(validator_set_id, 1);

        let descriptor = Cli::try_parse_from([
            "arc-node",
            "recovery",
            "verify-descriptor",
            "--descriptor",
            "arc-recovery-checkpoint-descriptor.json",
            "--genesis",
            "genesis.toml",
        ])
        .unwrap();
        let Some(OperatorCommand::Recovery {
            command:
                RecoveryCommand::VerifyDescriptor {
                    descriptor,
                    genesis,
                },
        }) = descriptor.operator_command
        else {
            panic!("recovery verify-descriptor command was not parsed")
        };
        assert_eq!(descriptor, "arc-recovery-checkpoint-descriptor.json");
        assert_eq!(genesis, "genesis.toml");

        assert!(
            Cli::try_parse_from([
                "arc-node",
                "recovery",
                "import",
                "--checkpoint",
                "candidate.arcchkpt",
            ])
            .is_err(),
            "activation must require data-dir, genesis, and the exact manifest pin"
        );
    }

    #[test]
    fn recovery_dag_binding_archives_legacy_history_and_refuses_ambiguity() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-binding-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let legacy = data_dir.join("dag-wal");
        std::fs::create_dir(&legacy).unwrap();
        std::fs::write(legacy.join("wal-00000000.bin"), b"legacy-history").unwrap();
        let manifest_hash = hash_bytes(b"manifest");

        let archive = archive_legacy_dag_wal(&data_dir, manifest_hash)
            .unwrap()
            .expect("legacy WAL should be archived");
        assert!(!legacy.exists());
        assert_eq!(
            std::fs::read(archive.join("wal-00000000.bin")).unwrap(),
            b"legacy-history"
        );

        std::fs::create_dir(&legacy).unwrap();
        assert!(archive_legacy_dag_wal(&data_dir, manifest_hash).is_err());
        assert!(legacy.is_dir(), "a conflicting legacy WAL must remain live");
        assert_eq!(
            std::fs::read(archive.join("wal-00000000.bin")).unwrap(),
            b"legacy-history",
            "create-only archival must not replace the first preserved history"
        );
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn node_data_lock_satisfies_the_private_file_contract_while_held() {
        let data_dir = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "arc-node-lock-private-test-{}",
            uuid::Uuid::new_v4()
        ));
        arc_crypto::secret_file::create_private_directory_tree(&data_dir).unwrap();
        let path = data_dir.join(".arc-node.lock");
        drop(
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .unwrap(),
        );

        let held = open_and_try_lock_node_data_file(&path, &data_dir).unwrap();
        #[cfg(windows)]
        drop(arc_crypto::secret_file::open_private_read_write(&path).unwrap());
        assert!(
            open_and_try_lock_node_data_file(&path, &data_dir).is_err(),
            "the lock still excludes a second node"
        );
        drop(held);
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn recovery_archive_restores_a_staged_legacy_directory_before_existence_check() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-staged-legacy-dag-archive-test-{}",
            uuid::Uuid::new_v4()
        ));
        arc_crypto::secret_file::create_private_directory_tree(&data_dir).unwrap();
        let legacy = data_dir.join("dag-wal");
        arc_crypto::secret_file::create_private_directory_tree(&legacy).unwrap();
        std::fs::write(legacy.join("wal-00000000.bin"), b"preserved-history").unwrap();
        let digest = arc_crypto::secret_file::namespace_path_digest(&legacy).unwrap();
        let staged = data_dir.join(format!(
            ".arc-private-directory-namespace-{digest}.rebarrier"
        ));
        arc_crypto::secret_file::windows_move_path_write_through(&legacy, &staged, false).unwrap();

        let manifest_hash = hash_bytes(b"staged-legacy-archive-manifest");
        let archive = archive_legacy_dag_wal(&data_dir, manifest_hash)
            .unwrap()
            .expect("staged legacy history must be restored and archived");
        assert_eq!(
            std::fs::read(archive.join("wal-00000000.bin")).unwrap(),
            b"preserved-history"
        );
        assert!(!staged.exists());
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn recovery_archive_rebarriers_a_visible_archive_on_absent_source_retry() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-visible-legacy-dag-archive-test-{}",
            uuid::Uuid::new_v4()
        ));
        arc_crypto::secret_file::create_private_directory_tree(&data_dir).unwrap();
        let legacy = data_dir.join("dag-wal");
        arc_crypto::secret_file::create_private_directory_tree(&legacy).unwrap();
        std::fs::write(legacy.join("wal-00000000.bin"), b"late-visible-history").unwrap();
        let manifest_hash = hash_bytes(b"visible-legacy-archive-manifest");
        let archive = data_dir.join(format!("dag-wal.pre-recovery-{}", manifest_hash.to_hex()));
        arc_crypto::secret_file::windows_move_path_write_through(&legacy, &archive, false).unwrap();
        assert!(!legacy.exists());

        let recovered = archive_legacy_dag_wal(&data_dir, manifest_hash)
            .unwrap()
            .expect("a visible exact archive must be verified on retry");
        assert!(
            arc_crypto::secret_file::same_private_directory_namespace(&recovered, &archive)
                .unwrap(),
            "the recovered archive must name the exact same Windows namespace despite extended or 8.3 path aliases"
        );
        assert_eq!(
            std::fs::read(recovered.join("wal-00000000.bin")).unwrap(),
            b"late-visible-history"
        );
        let digest = arc_crypto::secret_file::namespace_path_digest(&recovered).unwrap();
        assert!(
            !data_dir
                .join(format!(
                    ".arc-private-directory-namespace-{digest}.rebarrier"
                ))
                .exists()
        );
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn legacy_dag_round_discovery_restores_a_staged_latest_segment_first() {
        let dag_wal_path = std::env::temp_dir().join(format!(
            "arc-legacy-dag-staged-latest-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&dag_wal_path).unwrap();
        let older = dag_wal_path.join("wal-00000000.bin");
        let latest = dag_wal_path.join("wal-00000001.bin");

        let older_writer = arc_state::WalWriter::new(&older).unwrap();
        older_writer.append(
            arc_state::WalOp::Checkpoint(hash_bytes(b"older-segment")),
            3,
        );
        older_writer.sync().unwrap();
        drop(older_writer);

        let latest_writer = arc_state::WalWriter::new(&latest).unwrap();
        latest_writer.append(
            arc_state::WalOp::Checkpoint(hash_bytes(b"latest-segment")),
            7,
        );
        latest_writer.sync().unwrap();
        drop(latest_writer);

        let staged = dag_wal_path.join(".wal-00000001.bin.namespace-rebarrier");
        std::fs::rename(&latest, &staged).unwrap();
        assert_eq!(
            arc_state::latest_block_height_in_wal_dir(&dag_wal_path),
            3,
            "the fixture must demonstrate the pre-fix consensus-round rewind"
        );

        assert_eq!(
            restore_legacy_dag_wal_and_read_round(&dag_wal_path).unwrap(),
            7
        );
        assert!(latest.is_file());
        assert!(!staged.exists());
        std::fs::remove_dir_all(&dag_wal_path).unwrap();
    }

    #[test]
    fn recovery_dag_pin_atomic_publication_replaces_only_the_selected_pin() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-pin-replace-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let manifest_hash = hash_bytes(b"pin-replacement-manifest");
        let first = GenerationPin {
            sequence: 1,
            hash: hash_bytes(b"first-generation"),
        };
        let second = GenerationPin {
            sequence: 2,
            hash: hash_bytes(b"second-generation"),
        };

        write_recovery_dag_pin_atomically(&data_dir, manifest_hash, first).unwrap();
        write_recovery_dag_pin_atomically(&data_dir, manifest_hash, second).unwrap();
        assert_eq!(
            read_recovery_dag_pin(&data_dir, manifest_hash)
                .unwrap()
                .unwrap()
                .generation,
            second,
            "Windows pin rollover must use write-through replacement rather than a create-only rename"
        );
        assert_eq!(
            std::fs::read_dir(&data_dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
                .count(),
            0,
            "successful pin replacement must not strand a staging file"
        );
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn node_data_directory_lock_rejects_concurrent_owner_and_survives_stale_file() {
        let data_dir =
            std::env::temp_dir().join(format!("arc-node-data-lock-test-{}", uuid::Uuid::new_v4()));
        let mut first = acquire_node_data_dir_lock(&data_dir, None).unwrap();
        let error = acquire_node_data_dir_lock(&data_dir, None)
            .err()
            .expect("the retained startup namespace lock must reject a second owner");
        assert!(error.to_string().contains("already locked"), "{error}");

        first.finish_persistent_state_startup();
        let error = acquire_node_data_dir_lock(&data_dir, None)
            .err()
            .expect("the process-lifetime inner lock must reject a second owner");
        assert!(error.to_string().contains("already locked"), "{error}");

        drop(first);
        let second = acquire_node_data_dir_lock(&data_dir, None)
            .expect("the persistent lock file must be reusable after owner exit");
        drop(second);
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn node_data_directory_requires_an_existing_operator_parent() {
        let root = std::env::temp_dir().join(format!(
            "arc-node-missing-parent-test-{}",
            uuid::Uuid::new_v4()
        ));
        let data_dir = root.join("missing-parent").join("arc-data");
        let error = acquire_node_data_dir_lock(&data_dir, None)
            .err()
            .expect("ARC must not acknowledge state under an unproved missing ancestor");
        assert!(error.to_string().contains("parent"));
        assert!(!root.exists());
    }

    #[cfg(windows)]
    #[derive(Clone, Copy)]
    enum WindowsDesktopProofFixture {
        Exact,
        Missing,
        Invalid(&'static [u8]),
    }

    #[cfg(windows)]
    fn windows_desktop_lifecycle_fixture(
        label: &str,
        proof: WindowsDesktopProofFixture,
    ) -> (PathBuf, std::fs::File, [u8; 32]) {
        let parent = std::env::temp_dir().join(format!(
            "arc-node-desktop-lifecycle-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        arc_crypto::secret_file::create_private_directory_tree(&parent).unwrap();
        let data_dir = parent.join("arc-data");
        let data_guard =
            arc_crypto::secret_file::acquire_private_directory_namespace_lock(&data_dir).unwrap();
        data_guard.restore_interrupted().unwrap();
        arc_crypto::secret_file::create_private_directory_tree(data_guard.target()).unwrap();

        let control_dir = data_dir.join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        let control_guard =
            arc_crypto::secret_file::acquire_private_directory_namespace_lock(&control_dir)
                .unwrap();
        control_guard.restore_interrupted().unwrap();
        arc_crypto::secret_file::create_private_directory_tree(control_guard.target()).unwrap();
        control_guard.rebarrier_existing().unwrap();
        drop(control_guard);
        data_guard.rebarrier_existing().unwrap();
        drop(data_guard);
        let session_nonce = [0x5au8; 32];
        let proof = match proof {
            WindowsDesktopProofFixture::Exact => Some(
                arc_crypto::secret_file::desktop_lifecycle_namespace_proof(
                    &data_dir,
                    &session_nonce,
                )
                .unwrap(),
            ),
            WindowsDesktopProofFixture::Missing => None,
            WindowsDesktopProofFixture::Invalid(proof) => Some(proof.to_vec()),
        };
        if let Some(proof) = proof.as_deref() {
            assert!(
                arc_crypto::secret_file::durably_publish_new_private(
                    &arc_crypto::secret_file::desktop_lifecycle_namespace_proof_path(&data_dir)
                        .unwrap(),
                    proof,
                )
                .unwrap()
            );
        }
        let lifecycle_path =
            control_dir.join(arc_crypto::secret_file::DESKTOP_LIFECYCLE_LOCK_FILE_NAME);
        assert!(
            arc_crypto::secret_file::durably_publish_new_private(
                &lifecycle_path,
                &arc_crypto::secret_file::desktop_lifecycle_lock_payload(&session_nonce),
            )
            .unwrap()
        );
        let owner_path =
            control_dir.join(arc_crypto::secret_file::DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
        assert!(
            arc_crypto::secret_file::durably_publish_new_private(
                &owner_path,
                arc_crypto::secret_file::desktop_lifecycle_owner_lock_payload(),
            )
            .unwrap()
        );
        let lifecycle = arc_crypto::secret_file::open_private_read_write(&owner_path).unwrap();
        lifecycle.try_lock().unwrap();
        (data_dir, lifecycle, session_nonce)
    }

    #[cfg(windows)]
    #[test]
    fn desktop_namespace_proof_allows_node_and_prepared_state_with_live_lifecycle_handle() {
        let (data_dir, lifecycle, session_nonce) =
            windows_desktop_lifecycle_fixture("exact-proof", WindowsDesktopProofFixture::Exact);
        let mut node_lock = acquire_node_data_dir_lock(&data_dir, Some(&session_nonce)).unwrap();
        let genesis_hash = hash_bytes(b"desktop-prepared-state-genesis");
        let state = StateDB::with_genesis_persistent_recovery_in_prepared_directory(
            &[(hash_bytes(b"desktop-funded"), 123)],
            node_lock.prepared_directory(),
            arc_state::recovery::RecoveryNetworkPolicy {
                chain_id: "0x415243".into(),
                genesis_hash,
                recovery_epoch: 1,
                validator_set_id: 1,
                validators: Vec::new(),
                community_rewards_v1_activation_height: None,
            },
            None,
        )
        .unwrap();
        assert_eq!(state.height(), 0);
        node_lock.finish_persistent_state_startup();
        drop(state);
        drop(node_lock);
        lifecycle.unlock().unwrap();
        drop(lifecycle);
        std::fs::remove_dir_all(data_dir.parent().unwrap()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn live_desktop_handle_without_exact_namespace_proof_fails_closed() {
        for (label, proof, expected) in [
            (
                "missing-proof",
                WindowsDesktopProofFixture::Missing,
                "rebarrier",
            ),
            (
                "invalid-proof",
                WindowsDesktopProofFixture::Invalid(b"arc.desktop.lifecycle-namespace.v2\n"),
                "proof",
            ),
        ] {
            let (data_dir, lifecycle, session_nonce) =
                windows_desktop_lifecycle_fixture(label, proof);
            let sentinel = data_dir.join("preserved-history");
            std::fs::write(&sentinel, b"canonical history").unwrap();
            let error = acquire_node_data_dir_lock(&data_dir, Some(&session_nonce))
                .err()
                .expect("an unproved live descendant must prevent startup");
            assert!(error.to_string().contains(expected), "{error}");
            assert_eq!(std::fs::read(&sentinel).unwrap(), b"canonical history");
            lifecycle.unlock().unwrap();
            drop(lifecycle);
            std::fs::remove_dir_all(data_dir.parent().unwrap()).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn unlocked_lifecycle_ignores_stale_proof_and_runs_real_rebarrier() {
        let (data_dir, lifecycle, session_nonce) = windows_desktop_lifecycle_fixture(
            "unlocked-stale-proof",
            WindowsDesktopProofFixture::Invalid(b"truncated stale proof\n"),
        );
        let sentinel = data_dir.join("preserved-history");
        std::fs::write(&sentinel, b"canonical history").unwrap();
        lifecycle.unlock().unwrap();
        drop(lifecycle);

        let lock = acquire_node_data_dir_lock(&data_dir, Some(&session_nonce))
            .expect("an unlocked stale desktop session must use the real rebarrier path");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"canonical history");
        drop(lock);
        std::fs::remove_dir_all(data_dir.parent().unwrap()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn active_desktop_handoff_rejects_wrong_session_nonce() {
        let (data_dir, lifecycle, _session_nonce) = windows_desktop_lifecycle_fixture(
            "wrong-session-nonce",
            WindowsDesktopProofFixture::Exact,
        );
        let wrong_nonce = [0x44u8; 32];
        let error = acquire_node_data_dir_lock(&data_dir, Some(&wrong_nonce))
            .err()
            .expect("a delayed child from another desktop session must fail closed");
        assert!(error.to_string().contains("handoff"), "{error}");
        lifecycle.unlock().unwrap();
        drop(lifecycle);
        std::fs::remove_dir_all(data_dir.parent().unwrap()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn node_data_directory_lock_restores_staged_only_history_before_open() {
        let parent = std::env::temp_dir().join(format!(
            "arc-node-staged-data-test-{}",
            uuid::Uuid::new_v4()
        ));
        arc_crypto::secret_file::create_private_directory_tree(&parent).unwrap();
        let data_dir = parent.join("arc-data");
        arc_crypto::secret_file::create_private_directory_tree(&data_dir).unwrap();
        std::fs::write(data_dir.join("history"), b"preserved").unwrap();
        let digest = arc_crypto::secret_file::namespace_path_digest(&data_dir).unwrap();
        let staged = parent.join(format!(
            ".arc-private-directory-namespace-{digest}.rebarrier"
        ));
        arc_crypto::secret_file::windows_move_path_write_through(&data_dir, &staged, false)
            .unwrap();

        let lock = acquire_node_data_dir_lock(&data_dir, None).unwrap();
        assert_eq!(
            std::fs::read(data_dir.join("history")).unwrap(),
            b"preserved"
        );
        assert!(!staged.exists());
        drop(lock);
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn recovery_dag_binding_staging_names_are_exactly_scoped() {
        let nonce = "11".repeat(32);
        assert!(recovery_dag_binding_random_staging_name(&format!(
            ".{RECOVERY_DAG_BINDING_FILE}.1.{nonce}.tmp"
        )));
        assert!(recovery_dag_binding_random_staging_name(&format!(
            ".{RECOVERY_DAG_BINDING_FILE}.4294967295.{nonce}.replace"
        )));
        assert!(!recovery_dag_binding_random_staging_name(&format!(
            ".{RECOVERY_DAG_BINDING_FILE}.pid.{nonce}.tmp"
        )));
        assert!(!recovery_dag_binding_random_staging_name(&format!(
            ".{RECOVERY_DAG_BINDING_FILE}.1.{}.tmp",
            "AA".repeat(32)
        )));
        assert!(!recovery_dag_binding_random_staging_name(&format!(
            ".{RECOVERY_DAG_BINDING_FILE}.1.{nonce}.operator.tmp"
        )));
        assert!(!recovery_dag_binding_random_staging_name(&format!(
            ".{RECOVERY_DAG_BINDING_FILE}.new"
        )));
    }

    #[test]
    fn recovery_dag_binding_round_trip_is_exact_and_tamper_visible() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-file-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let path = data_dir.join(RECOVERY_DAG_BINDING_FILE);
        let binding = recovery_test_binding(arc_consensus::ConsensusDomain::new(
            hash_bytes(b"domain"),
            7,
            11,
        ));
        write_recovery_dag_binding_atomically(&path, &binding).unwrap();
        assert_eq!(read_recovery_dag_binding(&path).unwrap(), binding);

        let mut tampered = binding.clone();
        tampered.validator_set_commitment = hash_bytes(b"mutable-live-validator-set");
        std::fs::write(&path, serde_json::to_vec_pretty(&tampered).unwrap()).unwrap();
        assert_ne!(read_recovery_dag_binding(&path).unwrap(), binding);

        let staged_dir = data_dir.join("staged-crash");
        std::fs::create_dir(&staged_dir).unwrap();
        let staged_path = staged_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
        std::fs::write(&staged_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
        activate_recovery_dag_binding(&staged_dir, &binding).unwrap();
        assert!(!staged_path.exists());
        assert_eq!(
            read_recovery_dag_binding(&staged_dir.join(RECOVERY_DAG_BINDING_FILE)).unwrap(),
            binding
        );

        let active_and_identical_staged_dir = data_dir.join("active-and-identical-staged");
        std::fs::create_dir(&active_and_identical_staged_dir).unwrap();
        let active_path = active_and_identical_staged_dir.join(RECOVERY_DAG_BINDING_FILE);
        let resurrected_path =
            active_and_identical_staged_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
        std::fs::write(&active_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
        std::fs::write(
            &resurrected_path,
            serde_json::to_vec_pretty(&binding).unwrap(),
        )
        .unwrap();
        let random_staging = [
            active_and_identical_staged_dir.join(format!(
                ".{RECOVERY_DAG_BINDING_FILE}.1.{}.tmp",
                "11".repeat(32)
            )),
            active_and_identical_staged_dir.join(format!(
                ".{RECOVERY_DAG_BINDING_FILE}.1.{}.replace",
                "22".repeat(32)
            )),
        ];
        for path in &random_staging {
            std::fs::write(path, b"incomplete internal staging").unwrap();
        }
        let operator_file = active_and_identical_staged_dir
            .join(format!(".{RECOVERY_DAG_BINDING_FILE}.operator.tmp"));
        std::fs::write(&operator_file, b"operator file").unwrap();
        activate_recovery_dag_binding(&active_and_identical_staged_dir, &binding).unwrap();
        assert!(!resurrected_path.exists());
        assert!(random_staging.iter().all(|path| !path.exists()));
        assert!(operator_file.exists());
        assert_eq!(read_recovery_dag_binding(&active_path).unwrap(), binding);

        let active_and_partial_staged_dir = data_dir.join("active-and-partial-staged");
        std::fs::create_dir(&active_and_partial_staged_dir).unwrap();
        let active_path = active_and_partial_staged_dir.join(RECOVERY_DAG_BINDING_FILE);
        let resurrected_path =
            active_and_partial_staged_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
        std::fs::write(&active_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
        std::fs::write(&resurrected_path, b"{\"format_version\":").unwrap();
        activate_recovery_dag_binding(&active_and_partial_staged_dir, &binding).unwrap();
        assert!(!resurrected_path.exists());
        assert_eq!(read_recovery_dag_binding(&active_path).unwrap(), binding);

        let active_and_mismatched_staged_dir = data_dir.join("active-and-mismatched-staged");
        std::fs::create_dir(&active_and_mismatched_staged_dir).unwrap();
        let active_path = active_and_mismatched_staged_dir.join(RECOVERY_DAG_BINDING_FILE);
        let resurrected_path =
            active_and_mismatched_staged_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
        std::fs::write(&active_path, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
        std::fs::write(
            &resurrected_path,
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        assert!(
            activate_recovery_dag_binding(&active_and_mismatched_staged_dir, &binding).is_err()
        );
        assert!(resurrected_path.exists());

        let partial_dir = data_dir.join("partial-staged-crash");
        std::fs::create_dir(&partial_dir).unwrap();
        let partial_path = partial_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
        std::fs::write(&partial_path, b"{\"recovery_manifest_hash\":").unwrap();
        activate_recovery_dag_binding(&partial_dir, &binding).unwrap();
        assert!(!partial_path.exists());
        assert_eq!(
            read_recovery_dag_binding(&partial_dir.join(RECOVERY_DAG_BINDING_FILE)).unwrap(),
            binding
        );

        for (label, unrelated_first) in [
            ("staged-plus-unrelated-first", true),
            ("staged-plus-unrelated-last", false),
        ] {
            let ambiguous_dir = data_dir.join(label);
            std::fs::create_dir(&ambiguous_dir).unwrap();
            let staged = ambiguous_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new"));
            let unrelated = ambiguous_dir.join(if unrelated_first {
                "000-unrelated"
            } else {
                "zzz-unrelated"
            });
            if unrelated_first {
                std::fs::write(&unrelated, b"preexisting DAG data").unwrap();
            }
            std::fs::write(&staged, serde_json::to_vec_pretty(&binding).unwrap()).unwrap();
            if !unrelated_first {
                std::fs::write(&unrelated, b"preexisting DAG data").unwrap();
            }
            let error = activate_recovery_dag_binding(&ambiguous_dir, &binding).unwrap_err();
            assert!(error.to_string().contains("data without an active binding"));
            assert!(staged.exists());
            assert!(!ambiguous_dir.join(RECOVERY_DAG_BINDING_FILE).exists());
        }

        let mismatched_dir = data_dir.join("mismatched-staged-crash");
        std::fs::create_dir(&mismatched_dir).unwrap();
        std::fs::write(
            mismatched_dir.join(format!(".{RECOVERY_DAG_BINDING_FILE}.new")),
            serde_json::to_vec_pretty(&tampered).unwrap(),
        )
        .unwrap();
        assert!(activate_recovery_dag_binding(&mismatched_dir, &binding).is_err());
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn recovery_dag_binding_publication_is_create_only_on_windows() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-binding-create-only-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let path = data_dir.join(RECOVERY_DAG_BINDING_FILE);
        let binding = recovery_test_binding(arc_consensus::ConsensusDomain::new(
            hash_bytes(b"binding-create-only-domain"),
            7,
            11,
        ));
        write_recovery_dag_binding_atomically(&path, &binding).unwrap();

        let mut replacement = binding.clone();
        replacement.validator_set_commitment = hash_bytes(b"unapproved-replacement");
        assert!(
            write_recovery_dag_binding_atomically(&path, &replacement).is_err(),
            "a create-only recovery binding publication must refuse an existing live name"
        );
        assert_eq!(
            read_recovery_dag_binding(&path).unwrap(),
            binding,
            "a refused publication must preserve the checkpoint-bound recovery domain"
        );
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn recovery_dag_startup_quarantines_only_a_torn_final_active_batch() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-torn-startup-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let store = GenerationStore::new(data_dir.join("store"));
        let local_binding = recovery_test_binding(arc_consensus::ConsensusDomain::new(
            hash_bytes(b"domain"),
            7,
            11,
        ));
        let generation = store
            .create_initial(
                GenerationInput {
                    binding: recovery_test_generation_binding(&local_binding),
                    baseline_state: DagBaselineState {
                        height: 901,
                        block_hash: hash_bytes(b"block"),
                        dag_anchor: None,
                        state_root: hash_bytes(b"root"),
                    },
                    dag_cursor: DagCursor {
                        committed_block_count: 0,
                        next_dag_round: 101,
                        current_round: 101,
                        retention_floor_round: 101,
                        retention_ceiling_round: recovery_retention_ceiling(101).unwrap(),
                    },
                    retention_limits: RetentionLimits::default(),
                },
                std::iter::empty(),
            )
            .unwrap();
        let active_path = store.active_log_path(generation.pin);
        let valid_prefix_bytes = std::fs::metadata(&active_path).unwrap().len();
        let mut active = OpenOptions::new().append(true).open(&active_path).unwrap();
        active.write_all(&[0, 1]).unwrap();
        active.sync_all().unwrap();
        drop(active);

        let (records, summary) = stage_recovery_generation_records(&store, &generation).unwrap();
        assert!(records.is_empty());
        assert_eq!(summary.active_suffix, TornSuffix::Clean);
        assert_eq!(
            std::fs::metadata(&active_path).unwrap().len(),
            valid_prefix_bytes
        );
        assert!(
            std::fs::read_dir(store.root())
                .unwrap()
                .filter_map(|entry| entry.ok())
                .any(|entry| entry.file_name().to_string_lossy().contains(".torn-")),
            "the exact torn suffix must remain quarantined beside the generation store"
        );
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn recovery_dag_startup_repairs_exact_initial_and_successor_pin_crash_windows() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-pin-crash-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let state = StateDB::with_genesis(&[(hash_bytes(b"funded"), 100)]);
        state
            .execute_block_adaptive_at(&[], hash_bytes(b"producer"), 1)
            .unwrap();
        let mut local_binding = recovery_test_binding(arc_consensus::ConsensusDomain::new(
            hash_bytes(b"domain"),
            7,
            11,
        ));
        local_binding.source_height = 0;
        local_binding.transition_height = 1;
        let startup = RecoveryDagStartup {
            data_dir: data_dir.clone(),
            wal_dir: data_dir.join("generation-store"),
            binding: local_binding,
            archived_legacy_wal: None,
        };
        let store = GenerationStore::new(&startup.wal_dir);
        let baseline = canonical_dag_baseline(&state).unwrap();
        let input = GenerationInput {
            binding: recovery_test_generation_binding(&startup.binding),
            baseline_state: baseline,
            dag_cursor: DagCursor {
                committed_block_count: 0,
                next_dag_round: startup.binding.initial_consensus_round,
                current_round: startup.binding.initial_consensus_round,
                retention_floor_round: startup.binding.initial_consensus_round,
                retention_ceiling_round: recovery_retention_ceiling(
                    startup.binding.initial_consensus_round,
                )
                .unwrap(),
            },
            retention_limits: RetentionLimits::default(),
        };

        let initial = store
            .create_initial(input.clone(), std::iter::empty())
            .unwrap();
        assert!(
            read_recovery_dag_pin(&data_dir, startup.binding.manifest_hash)
                .unwrap()
                .is_none()
        );
        let (store, resumed_initial) =
            initialize_recovery_generation_store(&state, &startup).unwrap();
        assert_eq!(resumed_initial.pin, initial.pin);
        assert_eq!(
            read_recovery_dag_pin(&data_dir, startup.binding.manifest_hash)
                .unwrap()
                .unwrap()
                .generation,
            initial.pin
        );

        let successor = store
            .append(initial.pin, input, std::iter::empty())
            .unwrap();
        assert_eq!(
            read_recovery_dag_pin(&data_dir, startup.binding.manifest_hash)
                .unwrap()
                .unwrap()
                .generation,
            initial.pin
        );
        let (_, resumed_successor) =
            initialize_recovery_generation_store(&state, &startup).unwrap();
        assert_eq!(resumed_successor.pin, successor.pin);
        assert_eq!(
            read_recovery_dag_pin(&data_dir, startup.binding.manifest_hash)
                .unwrap()
                .unwrap()
                .generation,
            successor.pin
        );
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn live_rollover_projection_counts_shared_500_transaction_bodies_once_per_round() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-shared-body-projection-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let local_binding = recovery_test_binding(arc_consensus::ConsensusDomain::new(
            hash_bytes(b"shared-body-projection-domain"),
            7,
            11,
        ));
        let store = GenerationStore::new(data_dir.join("generation-store"));
        let generation = store
            .create_initial(
                GenerationInput {
                    binding: recovery_test_generation_binding(&local_binding),
                    baseline_state: DagBaselineState {
                        height: 1,
                        block_hash: hash_bytes(b"shared-body-baseline-block"),
                        dag_anchor: None,
                        state_root: hash_bytes(b"shared-body-baseline-root"),
                    },
                    dag_cursor: DagCursor {
                        committed_block_count: 0,
                        next_dag_round: 100,
                        current_round: 100,
                        retention_floor_round: 100,
                        retention_ceiling_round: 4_196,
                    },
                    retention_limits: RetentionLimits::default(),
                },
                std::iter::empty(),
            )
            .unwrap();
        let bodies: Vec<_> = (0..500u64)
            .map(|index| {
                RetainedDagRecord::transaction(
                    100,
                    hash_bytes(format!("shared-transaction-{index}").as_bytes()),
                    index.to_be_bytes().to_vec(),
                )
            })
            .collect();
        let mut writer = store
            .open_current_active_writer(&generation.manifest.binding, generation.pin)
            .unwrap();

        for validator in 0..6u64 {
            let mut batch = bodies.clone();
            batch.push(RetainedDagRecord::dag_block(
                100,
                hash_bytes(format!("validator-block-{validator}").as_bytes()),
                validator.to_be_bytes().to_vec(),
            ));
            let exact = writer.project_batch_usage(&batch).unwrap();
            assert_eq!(exact.appended_records, if validator == 0 { 501 } else { 1 });
            assert_eq!(
                exact.idempotently_omitted_records,
                if validator == 0 { 0 } else { 500 }
            );
            let projected =
                LiveRecoveryDagRollover::projected_usage(&generation, &writer, &batch).unwrap();
            assert_eq!(projected.0, 501 + validator);
            writer
                .append_batch(&batch, arc_node::recovery_dag_wal::ActiveDurability::Fsync)
                .unwrap();
        }
        assert_eq!(writer.inspection().record_count, 506);
        assert!(
            !LiveRecoveryDagRollover::projection_needs_rollover(
                &generation,
                LiveRecoveryDagRollover::projected_usage(&generation, &writer, &[]).unwrap(),
            ),
            "six 500-tx validator blocks must consume 506 records, not 3,006"
        );
        drop(writer);
        drop(store);
        std::fs::remove_dir_all(data_dir).unwrap();
    }

    #[test]
    fn recovery_generation_cursor_is_bound_to_the_canonical_anchor_after_skipped_rounds() {
        let dir = tempfile::tempdir().unwrap();
        let domain = arc_consensus::ConsensusDomain::new(hash_bytes(b"gap-anchor-domain"), 7, 11);
        let mut binding = recovery_test_binding(domain);
        binding.source_height = 0;
        binding.transition_height = 0;
        let round = binding.initial_consensus_round + 6;
        let anchor = hash_bytes(b"gap-anchor");
        let state = StateDB::with_genesis(&[(hash_bytes(b"account"), 100)]);
        state
            .execute_block_adaptive_at_with_proof(
                &[],
                hash_bytes(b"producer"),
                1000,
                DagBlock::decision_commitment(&domain, &anchor, round),
            )
            .unwrap();
        let startup = RecoveryDagStartup {
            data_dir: dir.path().to_path_buf(),
            wal_dir: dir.path().join("generations"),
            binding,
            archived_legacy_wal: None,
        };
        let mut baseline = canonical_dag_baseline(&state).unwrap();
        baseline.dag_anchor = Some(BaselineDagAnchor {
            hash: anchor,
            round,
        });
        let generation = GenerationStore::new(&startup.wal_dir)
            .create_initial(
                GenerationInput {
                    binding: recovery_test_generation_binding(&startup.binding),
                    baseline_state: baseline,
                    dag_cursor: DagCursor {
                        committed_block_count: 1,
                        next_dag_round: round + 1,
                        current_round: round + 1,
                        retention_floor_round: round + 1,
                        retention_ceiling_round: recovery_retention_ceiling(round + 1).unwrap(),
                    },
                    retention_limits: RetentionLimits::default(),
                },
                std::iter::empty(),
            )
            .unwrap();
        validate_recovery_generation_anchor(&state, &startup, &generation).unwrap();
        for mutation in 0..4 {
            let mut bad = generation.clone();
            match mutation {
                0 => {
                    bad.manifest
                        .baseline_state
                        .dag_anchor
                        .as_mut()
                        .unwrap()
                        .hash = hash_bytes(b"other")
                }
                1 => {
                    bad.manifest
                        .baseline_state
                        .dag_anchor
                        .as_mut()
                        .unwrap()
                        .round += 1
                }
                2 => bad.manifest.dag_cursor.next_dag_round += 1,
                _ => bad.manifest.baseline_state.dag_anchor = None,
            }
            assert!(validate_recovery_generation_anchor(&state, &startup, &bad).is_err());
        }
    }

    fn recovery_skip_certificate_for_test(
        validators: &[Hash256],
        keys: &[arc_crypto::KeyPair],
        domain: arc_consensus::ConsensusDomain,
        round: u64,
        absentee: Hash256,
        signer_count: usize,
    ) -> arc_consensus::view_change::SkipCertificate {
        use arc_consensus::view_change::{
            AbsenceReason, SkipCertificate, SkipVote, validator_set_hash,
        };

        let committee_engine = recovery_test_engine(validators, &domain);
        let committee = committee_engine.frozen_validator_set();
        let committee_hash = validator_set_hash(&committee);
        let votes = keys
            .iter()
            .filter(|key| key.address() != absentee)
            .take(signer_count)
            .map(|key| {
                SkipVote::sign(
                    domain,
                    committee_hash,
                    round,
                    absentee,
                    AbsenceReason::NoBlock,
                    committee.quorum,
                    key,
                )
                .unwrap()
            })
            .collect();
        SkipCertificate::new(
            domain,
            committee_hash,
            round,
            absentee,
            AbsenceReason::NoBlock,
            votes,
        )
    }

    #[test]
    fn recovery_generation_replays_certified_leader_gap_compacts_and_restarts() {
        use arc_node::recovery_dag_wal::BaselineDagAnchor;

        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-certified-gap-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();

        let domain = arc_consensus::ConsensusDomain::new(hash_bytes(b"certified-gap-domain"), 3, 9);
        let mut binding = recovery_test_binding(domain);
        binding.source_height = 0;
        binding.transition_height = 1;
        let startup = RecoveryDagStartup {
            data_dir: data_dir.clone(),
            wal_dir: data_dir.join("generation-store"),
            binding,
            archived_legacy_wal: None,
        };

        let keys: Vec<_> = (0..6)
            .map(|index| {
                arc_crypto::KeyPair::from_ed25519_secret_bytes(
                    &hash_bytes(format!("recovery-gap-key-{index}").as_bytes()).0,
                )
            })
            .collect();
        let validators: Vec<_> = keys.iter().map(arc_crypto::KeyPair::address).collect();
        let bootstrap = startup.binding.initial_consensus_round;
        let mut sorted_validators = validators.clone();
        sorted_validators.sort_by_key(|address| address.0);
        let absentee = sorted_validators[bootstrap as usize % sorted_validators.len()];
        let certificate =
            recovery_skip_certificate_for_test(&validators, &keys, domain, bootstrap, absentee, 5);
        let committee_engine = recovery_test_engine(&validators, &domain);
        assert!(
            certificate
                .verify(&domain, &committee_engine.frozen_validator_set())
                .is_ok()
        );

        let first_round: Vec<_> = validators
            .iter()
            .filter(|author| **author != absentee)
            .map(|author| recovery_test_block(*author, bootstrap, Vec::new(), &domain))
            .collect();
        assert_eq!(first_round.len(), 5);
        let mut blocks_by_round = vec![first_round];
        for round in bootstrap + 1..=bootstrap + 5 {
            let parents = blocks_by_round
                .last()
                .unwrap()
                .iter()
                .map(|block| block.hash)
                .collect::<Vec<_>>();
            blocks_by_round.push(
                validators
                    .iter()
                    .map(|author| recovery_test_block(*author, round, parents.clone(), &domain))
                    .collect(),
            );
        }

        let candidate_round = bootstrap + 1;
        let candidate_leader =
            sorted_validators[candidate_round as usize % sorted_validators.len()];
        let candidate = blocks_by_round[1]
            .iter()
            .find(|block| block.author == candidate_leader)
            .unwrap()
            .clone();

        let state = StateDB::with_genesis(&[(hash_bytes(b"gap-funded"), 100)]);
        state
            .execute_block_adaptive_at_with_proof(
                &[],
                validators[0],
                bootstrap,
                hash_bytes(b"certified-gap-baseline"),
            )
            .unwrap();
        let baseline = state.get_block(1).unwrap();
        assert_ne!(baseline.header.state_root, Hash256::ZERO);
        state
            .execute_block_adaptive_at_with_proof(
                &[],
                candidate.author,
                candidate.round,
                candidate.state_decision_commitment(&domain),
            )
            .unwrap();
        assert_eq!(state.height(), 2);
        assert_eq!(
            state.get_block(2).unwrap().header.proof_hash,
            candidate.state_decision_commitment(&domain)
        );

        let certificate_payload = bincode::serialize(&certificate).unwrap();
        let mut records = vec![RetainedDagRecord::absence_certificate(
            bootstrap,
            hash_bytes(&certificate_payload),
            certificate_payload,
        )];
        for round_blocks in &blocks_by_round {
            records.extend(round_blocks.iter().map(|block| {
                RetainedDagRecord::dag_block(
                    block.round,
                    block.hash,
                    bincode::serialize(block).unwrap(),
                )
            }));
        }

        let store = GenerationStore::new(&startup.wal_dir);
        let generation = store
            .create_initial(
                GenerationInput {
                    binding: recovery_test_generation_binding(&startup.binding),
                    baseline_state: DagBaselineState {
                        height: 1,
                        block_hash: baseline.hash,
                        state_root: baseline.header.state_root,
                        dag_anchor: None,
                    },
                    dag_cursor: DagCursor {
                        committed_block_count: 0,
                        next_dag_round: bootstrap,
                        current_round: bootstrap,
                        retention_floor_round: bootstrap,
                        retention_ceiling_round: recovery_retention_ceiling(bootstrap).unwrap(),
                    },
                    retention_limits: RetentionLimits::default(),
                },
                records.clone(),
            )
            .unwrap();
        validate_recovery_generation_anchor(&state, &startup, &generation).unwrap();
        let (staged, staged_summary) =
            stage_recovery_generation_records(&store, &generation).unwrap();
        assert_eq!(staged, records);

        let first_engine = recovery_test_engine(&validators, &domain);
        let first =
            replay_recovery_dag_generation(&first_engine, &state, &startup, &generation, &staged)
                .unwrap();
        assert_eq!(
            first.repaired_commit,
            Some((candidate.hash, candidate.round))
        );
        assert_eq!(first.next_commit_round, candidate.round + 1);
        assert_eq!(first_engine.committed_blocks(), vec![candidate.hash]);

        let mut with_commit = staged.clone();
        with_commit.push(RetainedDagRecord::commit(candidate.round, candidate.hash));
        let committed_engine = recovery_test_engine(&validators, &domain);
        let committed_replay = replay_recovery_dag_generation(
            &committed_engine,
            &state,
            &startup,
            &generation,
            &with_commit,
        )
        .unwrap();
        assert!(committed_replay.repaired_commit.is_none());
        assert_eq!(committed_replay.next_commit_round, candidate.round + 1);

        for mutation in 0..4 {
            let mut invalid = staged.clone();
            match mutation {
                0 => invalid.retain(|record| record.kind != RetainedRecordKind::AbsenceCertificate),
                1 => invalid[0].round += 1,
                2 => invalid[0].object_hash = hash_bytes(b"altered-envelope"),
                _ => {
                    let mut thin = certificate.clone();
                    thin.votes.truncate(4);
                    invalid[0].payload = bincode::serialize(&thin).unwrap();
                    invalid[0].object_hash = hash_bytes(&invalid[0].payload);
                }
            }
            let engine = recovery_test_engine(&validators, &domain);
            assert!(
                replay_recovery_dag_generation(&engine, &state, &startup, &generation, &invalid,)
                    .is_err(),
                "mutation {mutation} must not authorize recovery"
            );
        }

        let compacted = compact_replayed_recovery_generation(
            &store,
            &state,
            &startup,
            &generation,
            &staged_summary,
            &first_engine,
            &staged,
        )
        .unwrap();
        assert_eq!(
            compacted.manifest.baseline_state.dag_anchor,
            Some(BaselineDagAnchor {
                hash: candidate.hash,
                round: candidate.round,
            })
        );
        assert_eq!(
            compacted.manifest.dag_cursor.next_dag_round,
            candidate.round + 1
        );
        let (compacted_records, _) = stage_recovery_generation_records(&store, &compacted).unwrap();
        assert!(compacted_records.iter().all(|record| {
            record.kind != RetainedRecordKind::AbsenceCertificate
                && record.kind != RetainedRecordKind::Commit
                && record.round > candidate.round
        }));

        let mut tampered = compacted.clone();
        tampered
            .manifest
            .baseline_state
            .dag_anchor
            .as_mut()
            .unwrap()
            .hash = hash_bytes(b"not-the-canonical-decision");
        assert!(validate_recovery_generation_anchor(&state, &startup, &tampered).is_err());

        validate_recovery_generation_anchor(&state, &startup, &compacted).unwrap();
        let second_engine = recovery_test_engine(&validators, &domain);
        let second = replay_recovery_dag_generation(
            &second_engine,
            &state,
            &startup,
            &compacted,
            &compacted_records,
        )
        .unwrap();
        assert_eq!(second.repaired_commit, None);
        assert_eq!(second.current_round, bootstrap + 6);
        assert_eq!(second.next_commit_round, candidate.round + 1);
        assert_eq!(state.height(), 2);
        let (_, reopened_summary) = stage_recovery_generation_records(&store, &compacted).unwrap();
        let unchanged = compact_replayed_recovery_generation(
            &store,
            &state,
            &startup,
            &compacted,
            &reopened_summary,
            &second_engine,
            &compacted_records,
        )
        .unwrap();
        assert_eq!(unchanged.pin, compacted.pin);

        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn recovery_gap_needs_a_valid_quorum_certificate_before_round_advance() {
        let domain = arc_consensus::ConsensusDomain::new(hash_bytes(b"gap-negative-domain"), 3, 9);
        let mut binding = recovery_test_binding(domain);
        binding.source_consensus_round = 100;
        binding.initial_consensus_round = 101;
        let keys: Vec<_> = (0..6)
            .map(|index| {
                arc_crypto::KeyPair::from_ed25519_secret_bytes(
                    &hash_bytes(format!("recovery-gap-key-{index}").as_bytes()).0,
                )
            })
            .collect();
        let validators: Vec<_> = keys.iter().map(arc_crypto::KeyPair::address).collect();
        let bootstrap = binding.initial_consensus_round;
        let mut sorted = validators.clone();
        sorted.sort_by_key(|address| address.0);
        let absentee = sorted[bootstrap as usize % sorted.len()];

        let wrong_domain =
            arc_consensus::ConsensusDomain::new(hash_bytes(b"wrong-gap-domain"), 3, 9);
        let wrong_certificate = recovery_skip_certificate_for_test(
            &validators,
            &keys,
            wrong_domain,
            bootstrap,
            absentee,
            5,
        );
        let valid_domain_engine = recovery_test_engine(&validators, &domain);
        assert!(
            valid_domain_engine
                .register_skip_certificate(wrong_certificate)
                .is_err()
        );
        assert!(!valid_domain_engine.has_skip_certificate(bootstrap, &absentee));

        let below_quorum =
            recovery_skip_certificate_for_test(&validators, &keys, domain, bootstrap, absentee, 4);
        let quorum_engine = recovery_test_engine(&validators, &domain);
        assert!(
            below_quorum
                .verify(&domain, &quorum_engine.frozen_validator_set())
                .is_err()
        );
        assert!(
            quorum_engine
                .register_skip_certificate(below_quorum)
                .is_err()
        );

        let no_certificate_engine = recovery_test_engine(&validators, &domain);
        no_certificate_engine
            .install_recovery_cursor(binding.source_consensus_round)
            .unwrap();
        no_certificate_engine
            .install_recovery_generation_cursor(bootstrap, bootstrap, bootstrap)
            .unwrap();
        let survivors: Vec<_> = validators
            .iter()
            .filter(|author| **author != absentee)
            .map(|author| recovery_test_block(*author, bootstrap, Vec::new(), &domain))
            .collect();
        assert_eq!(survivors.len(), 5);
        for block in survivors {
            no_certificate_engine.receive_block(&block).unwrap();
            no_certificate_engine.advance_round();
        }
        assert_eq!(no_certificate_engine.current_round(), bootstrap);
        assert!(!no_certificate_engine.has_skip_certificate(bootstrap, &absentee));
    }

    #[test]
    fn recovery_dag_restart_replays_compacts_and_repairs_certified_commit() {
        let data_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-replay-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&data_dir).unwrap();
        let domain = arc_consensus::ConsensusDomain::new(hash_bytes(b"domain"), 7, 11);
        let mut binding = recovery_test_binding(domain);
        binding.source_height = 0;
        binding.transition_height = 0;
        let validators: Vec<Hash256> = (0..4).map(|index| hash_bytes(&[index as u8])).collect();
        let bootstrap = binding.initial_consensus_round;

        let transaction_key = arc_crypto::KeyPair::generate_ed25519();
        let mut transaction = arc_types::Transaction::new_transfer(
            transaction_key.address(),
            hash_bytes(b"recipient"),
            7,
            0,
        );
        transaction
            .sign_in_domain(&transaction_key, &domain.domain_hash)
            .unwrap();

        let mut round_0: Vec<_> = validators
            .iter()
            .map(|author| recovery_test_block(*author, bootstrap, Vec::new(), &domain))
            .collect();
        round_0[0].transactions = vec![transaction.hash];
        round_0[0].ordering_commitment =
            DagBlock::compute_ordering_commitment(&round_0[0].transactions);
        round_0[0].hash = round_0[0].compute_hash_in_domain(&domain);
        let parents_0: Vec<_> = round_0.iter().map(|block| block.hash).collect();
        let round_1: Vec<_> = validators
            .iter()
            .map(|author| recovery_test_block(*author, bootstrap + 1, parents_0.clone(), &domain))
            .collect();
        let parents_1: Vec<_> = round_1.iter().map(|block| block.hash).collect();
        let round_2: Vec<_> = validators
            .iter()
            .map(|author| recovery_test_block(*author, bootstrap + 2, parents_1.clone(), &domain))
            .collect();

        let mut sorted_validators = validators.clone();
        sorted_validators.sort_by_key(|address| address.0);
        let leader = sorted_validators[bootstrap as usize % sorted_validators.len()];
        let leader_hash = round_0
            .iter()
            .find(|block| block.author == leader)
            .unwrap()
            .hash;
        let leader_block = round_0
            .iter()
            .find(|block| block.hash == leader_hash)
            .unwrap();
        let state = StateDB::with_genesis(&[(transaction_key.address(), 100)]);
        let canonical_transactions = if leader_block.transactions.is_empty() {
            Vec::new()
        } else {
            vec![transaction.clone()]
        };
        state
            .execute_block_adaptive_at_with_proof(
                &canonical_transactions,
                leader,
                bootstrap,
                leader_block.state_decision_commitment(&domain),
            )
            .unwrap();
        let generation_records: Vec<_> = std::iter::once(RetainedDagRecord::transaction(
            bootstrap,
            transaction.hash,
            bincode::serialize(&transaction).unwrap(),
        ))
        .chain(round_0.iter().chain(&round_1).chain(&round_2).map(|block| {
            RetainedDagRecord::dag_block(
                block.round,
                block.hash,
                bincode::serialize(block).unwrap(),
            )
        }))
        .chain(std::iter::once(RetainedDagRecord::commit(
            bootstrap,
            leader_hash,
        )))
        .collect();
        let startup = RecoveryDagStartup {
            data_dir: data_dir.clone(),
            wal_dir: data_dir.join("generation-store"),
            binding,
            archived_legacy_wal: None,
        };
        let store = GenerationStore::new(&startup.wal_dir);
        let genesis = state.get_block(0).unwrap();
        let generation = store
            .create_initial(
                GenerationInput {
                    binding: recovery_test_generation_binding(&startup.binding),
                    baseline_state: DagBaselineState {
                        height: 0,
                        block_hash: genesis.hash,
                        dag_anchor: None,
                        state_root: hash_bytes(b"test-transition-root"),
                    },
                    dag_cursor: DagCursor {
                        committed_block_count: 0,
                        next_dag_round: bootstrap,
                        current_round: bootstrap,
                        retention_floor_round: bootstrap,
                        retention_ceiling_round: recovery_retention_ceiling(bootstrap).unwrap(),
                    },
                    retention_limits: RetentionLimits {
                        max_records: 16,
                        max_payload_bytes: 16 * 1024 * 1024,
                    },
                },
                generation_records.clone(),
            )
            .unwrap();
        let (staged, _) = stage_recovery_generation_records(&store, &generation).unwrap();
        assert_eq!(staged, generation_records);

        for _ in 0..2 {
            let engine = recovery_test_engine(&validators, &domain);
            let replay =
                replay_recovery_dag_generation(&engine, &state, &startup, &generation, &staged)
                    .unwrap();
            assert_eq!(replay.current_round, bootstrap + 3);
            assert_eq!(replay.next_commit_round, bootstrap + 1);
            assert_eq!(
                replay
                    .transactions
                    .iter()
                    .map(|transaction| transaction.hash)
                    .collect::<Vec<_>>(),
                vec![transaction.hash]
            );
            assert!(replay.repaired_commit.is_none());
            assert_eq!(engine.committed_blocks(), vec![leader_hash]);
        }

        let compact_engine = recovery_test_engine(&validators, &domain);
        replay_recovery_dag_generation(&compact_engine, &state, &startup, &generation, &staged)
            .unwrap();
        let active_writer = store
            .open_current_active_writer(&generation.manifest.binding, generation.pin)
            .unwrap();
        let live_rollover = LiveRecoveryDagRollover {
            store: GenerationStore::new(&startup.wal_dir),
            startup: startup.clone(),
            current: parking_lot::Mutex::new(generation.clone()),
        };
        let successor_writer = live_rollover
            .prepare_append(&state, &compact_engine, active_writer, &[])
            .unwrap();
        drop(successor_writer);
        let compacted = live_rollover.current.lock().clone();
        assert_eq!(compacted.pin.sequence, 1);
        assert_eq!(compacted.manifest.baseline_state.height, 1);
        assert_eq!(
            read_recovery_dag_pin(&data_dir, startup.binding.manifest_hash)
                .unwrap()
                .unwrap()
                .generation,
            compacted.pin
        );
        let (compacted_records, compacted_summary) =
            stage_recovery_generation_records(&store, &compacted).unwrap();
        assert_eq!(compacted_summary.active_record_count, 0);
        assert!(compacted_records.iter().all(
            |record| record.kind != RetainedRecordKind::Commit && record.round > bootstrap
        ));
        let restart_engine = recovery_test_engine(&validators, &domain);
        let replay = replay_recovery_dag_generation(
            &restart_engine,
            &state,
            &startup,
            &compacted,
            &compacted_records,
        )
        .unwrap();
        assert_eq!(replay.next_commit_round, bootstrap + 1);
        assert!(replay.repaired_commit.is_none());

        let repair_dir = std::env::temp_dir().join(format!(
            "arc-recovery-dag-repair-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir(&repair_dir).unwrap();
        let repair_startup = RecoveryDagStartup {
            data_dir: repair_dir.clone(),
            wal_dir: repair_dir.join("generation-store"),
            binding: startup.binding.clone(),
            archived_legacy_wal: None,
        };
        let repair_store = GenerationStore::new(&repair_startup.wal_dir);
        let repair_records: Vec<_> = generation_records
            .iter()
            .filter(|record| record.kind != RetainedRecordKind::Commit)
            .cloned()
            .collect();
        let repair_generation = repair_store
            .create_initial(
                GenerationInput {
                    binding: recovery_test_generation_binding(&repair_startup.binding),
                    baseline_state: generation.manifest.baseline_state.clone(),
                    dag_cursor: generation.manifest.dag_cursor.clone(),
                    retention_limits: RetentionLimits::default(),
                },
                repair_records.clone(),
            )
            .unwrap();
        let repair_engine = recovery_test_engine(&validators, &domain);
        let replay = replay_recovery_dag_generation(
            &repair_engine,
            &state,
            &repair_startup,
            &repair_generation,
            &repair_records,
        )
        .unwrap();
        assert_eq!(replay.next_commit_round, bootstrap + 1);
        assert_eq!(replay.repaired_commit, Some((leader_hash, bootstrap)));
        assert_eq!(repair_engine.committed_blocks(), vec![leader_hash]);

        let wrong_domain = arc_consensus::ConsensusDomain::new(hash_bytes(b"wrong"), 7, 11);
        let engine = recovery_test_engine(&validators, &wrong_domain);
        assert!(
            replay_recovery_dag_generation(&engine, &state, &startup, &generation, &staged,)
                .is_err()
        );
        std::fs::remove_dir_all(&repair_dir).unwrap();
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn legacy_recovery_validator_file_accepts_only_canonical_eight_positive_stakes() {
        let path = std::env::temp_dir().join(format!(
            "arc-legacy-validator-set-{}.json",
            uuid::Uuid::new_v4()
        ));
        let mut records: Vec<_> = (0..8)
            .map(|index| {
                json!({
                    "address": hash_bytes(format!("legacy-{index}").as_bytes()).to_hex(),
                    "stake": 5_000_000,
                })
            })
            .collect();
        std::fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();
        let parsed = load_legacy_recovery_validator_file(path.to_str().unwrap()).unwrap();
        assert_eq!(parsed.len(), 8);
        assert_eq!(parsed.iter().map(|entry| entry.1).sum::<u64>(), 40_000_000);

        records.extend((0..10).map(|index| {
            json!({
                "address": hash_bytes(format!("phantom-peer-{index}").as_bytes()).to_hex(),
                "stake": 0,
            })
        }));
        std::fs::write(&path, serde_json::to_vec(&records).unwrap()).unwrap();
        let error = load_legacy_recovery_validator_file(path.to_str().unwrap()).unwrap_err();
        assert!(format!("{error:#}").contains("exactly 8 validators"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn whole_worker_attestation_nonce_store_role_gating_and_fail_closed_startup() {
        assert!(!whole_model_community_worker_active(false, false));
        assert!(!whole_model_community_worker_active(false, true));
        assert!(!whole_model_community_worker_active(true, false));
        assert!(whole_model_community_worker_active(true, true));

        let dir = tempfile::tempdir().unwrap();
        let worker = arc_crypto::KeyPair::generate_ed25519();

        let disabled =
            open_whole_worker_attestation_nonce_store(dir.path(), worker.address(), false).unwrap();
        assert!(disabled.is_none());
        assert!(
            !dir.path()
                .join(arc_node::worker_attestation_nonce::ATTESTATION_NONCE_DIR_NAME)
                .exists()
        );

        let mut store =
            open_whole_worker_attestation_nonce_store(dir.path(), worker.address(), true)
                .unwrap()
                .unwrap();
        assert_eq!(
            store.next_nonce(),
            arc_node::worker_attestation_nonce::DURABLE_ATTESTATION_NONCE_BASE
        );
        let state_path = store.state_path().to_path_buf();
        assert!(
            open_whole_worker_attestation_nonce_store(dir.path(), worker.address(), true).is_err()
        );
        let reserved = store.reserve_next_nonce().unwrap();
        assert_eq!(
            reserved,
            arc_node::worker_attestation_nonce::DURABLE_ATTESTATION_NONCE_BASE
        );
        drop(store);

        let reopened =
            open_whole_worker_attestation_nonce_store(dir.path(), worker.address(), true)
                .unwrap()
                .unwrap();
        assert_eq!(
            reopened.next_nonce(),
            arc_node::worker_attestation_nonce::DURABLE_ATTESTATION_NONCE_BASE + 1
        );
        drop(reopened);

        arc_crypto::secret_file::durably_replace_private(&state_path, b"corrupt-state").unwrap();
        let corrupt_err =
            open_whole_worker_attestation_nonce_store(dir.path(), worker.address(), true)
                .unwrap_err();
        assert!(
            format!("{corrupt_err:#}").contains("durable community worker attestation nonce store")
        );
    }

    #[tokio::test]
    async fn whole_worker_failure_control_halts_registration_and_signals_owned_shutdown() {
        use std::future::Future as _;

        let status = Arc::new(arc_node::community_worker::CommunityWorkerStatus::new(
            "0x1111",
            "worker-test",
            2,
            false,
        ));
        status.record_registration_round(2);
        let (whole_worker_stop_tx, whole_worker_stop_rx) = tokio::sync::watch::channel(false);
        let (background_tx, background_rx) = tokio::sync::watch::channel(false);
        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let fatal_error = Arc::new(std::sync::Mutex::new(None));
        let control = WholeWorkerFailureControl {
            status: status.clone(),
            whole_worker_stop_tx,
            chain_participation: false,
            background_admission_shutdown_tx: background_tx,
            shutdown_tx,
            fatal_error: fatal_error.clone(),
        };

        let (primary_tx, primary_rx) = tokio::sync::watch::channel(false);
        let mut primary = Some(primary_rx.clone());
        let mut secondary = Some(whole_worker_stop_rx.clone());
        let wait_fut = wait_for_any_runtime_shutdown(&mut primary, &mut secondary);
        tokio::pin!(wait_fut);
        let waker = std::task::Waker::noop();
        let mut poll_cx = std::task::Context::from_waker(waker);
        assert!(
            matches!(
                wait_fut.as_mut().poll(&mut poll_cx),
                std::task::Poll::Pending
            ),
            "wait_for_any_runtime_shutdown must remain pending while both senders are alive and false"
        );
        assert!(!*primary_rx.borrow());
        assert!(!*whole_worker_stop_rx.borrow());

        control.halt_on_attestation_failure("nonce store exhausted".to_string());

        let snapshot = status.snapshot();
        assert_eq!(snapshot.jobs_failed, 1);
        assert_eq!(snapshot.coordinators_registered, 0);
        assert_eq!(
            snapshot.state,
            arc_node::community_worker::WorkerState::Reconnecting
        );
        assert!(!*primary_rx.borrow());
        assert!(*whole_worker_stop_rx.borrow());
        assert!(*background_rx.borrow());
        assert!(*shutdown_rx.borrow());
        assert_eq!(
            fatal_error.lock().unwrap().as_deref(),
            Some("nonce store exhausted")
        );

        tokio::time::timeout(std::time::Duration::from_secs(5), wait_fut)
            .await
            .expect("secondary whole_worker_stop_rx alone must wake wait_for_any_runtime_shutdown");
        assert!(!*primary_rx.borrow());

        let mut primary_after = Some(primary_rx.clone());
        let mut secondary_after = Some(whole_worker_stop_rx);
        let stopped = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            sleep_or_any_runtime_shutdown(
                &mut primary_after,
                &mut secondary_after,
                std::time::Duration::from_secs(30),
            ),
        )
        .await
        .expect("secondary whole_worker_stop_rx alone must wake sleep_or_any_runtime_shutdown");
        assert!(stopped);
        assert!(!*primary_rx.borrow());
        drop(primary_tx);

        let validator_status = Arc::new(arc_node::community_worker::CommunityWorkerStatus::new(
            "0x2222",
            "validator-test",
            1,
            false,
        ));
        validator_status.record_registration_round(1);
        let (val_stop_tx, val_stop_rx) = tokio::sync::watch::channel(false);
        let (val_bg_tx, val_bg_rx) = tokio::sync::watch::channel(false);
        let (val_shutdown_tx, val_shutdown_rx) = tokio::sync::watch::channel(false);
        let val_fatal_error = Arc::new(std::sync::Mutex::new(None));
        let validator_control = WholeWorkerFailureControl {
            status: validator_status.clone(),
            whole_worker_stop_tx: val_stop_tx,
            chain_participation: true,
            background_admission_shutdown_tx: val_bg_tx,
            shutdown_tx: val_shutdown_tx,
            fatal_error: val_fatal_error.clone(),
        };

        validator_control.halt_on_attestation_failure("nonce io error".to_string());

        let validator_snapshot = validator_status.snapshot();
        assert_eq!(validator_snapshot.jobs_failed, 1);
        assert_eq!(validator_snapshot.coordinators_registered, 0);
        assert_eq!(
            validator_snapshot.state,
            arc_node::community_worker::WorkerState::Reconnecting
        );
        assert!(*val_stop_rx.borrow());
        assert!(!*val_bg_rx.borrow());
        assert!(!*val_shutdown_rx.borrow());
        assert!(val_fatal_error.lock().unwrap().is_none());
    }
}

#[cfg(test)]
mod model_autodiscovery_policy_tests {
    use super::*;

    fn parse_guarded_observer() -> Cli {
        Cli::try_parse_from(["arc-node", "--no-model-autodiscovery"]).unwrap()
    }

    #[test]
    fn stake_zero_and_community_preserve_autodiscovery_until_opt_out() {
        let help = Cli::command().render_help().to_string();
        assert!(
            help.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
                .any(|token| token == "--no-model-autodiscovery"),
            "CLI help must advertise --no-model-autodiscovery as a standalone token"
        );

        for args in [
            vec!["arc-node"],
            vec!["arc-node", "--stake", "0"],
            vec!["arc-node", "--community"],
            vec!["arc-node", "--stake", "500000", "--community"],
            vec!["arc-node", "--community-mode"],
            vec!["arc-node", "--stake", "0", "--no-community"],
        ] {
            let cli = Cli::try_parse_from(&args).unwrap();
            assert!(!cli.no_model_autodiscovery, "{args:?}");
            assert!(
                should_auto_discover_model(&cli).unwrap(),
                "{args:?} must preserve standalone auto-discovery"
            );
        }

        for args in [
            vec!["arc-node", "--stake", "500000"],
            vec!["arc-node", "--model", "/tmp/test.gguf"],
            vec!["arc-node", "--stake", "0", "--no-model-autodiscovery"],
            vec![
                "arc-node",
                "--stake",
                "0",
                "--no-community",
                "--no-model-autodiscovery",
            ],
            vec![
                "arc-node",
                "--stake",
                "0",
                "--min-stake",
                "0",
                "--community-mode",
                "--community-rpc-url",
                "https://149.28.32.76",
                "--no-model-autodiscovery",
            ],
            vec![
                "arc-node",
                "--community-shard-worker",
                "--model",
                "/tmp/test.gguf",
                "--community-shard-coordinator-url",
                "https://coordinator.example.com",
                "--community-shard-coordinator-id",
                "1111111111111111111111111111111111111111111111111111111111111111",
                "--community-shard-transaction-domain",
                "2222222222222222222222222222222222222222222222222222222222222222",
                "--community-shard-expected-model-id",
                "3333333333333333333333333333333333333333333333333333333333333333",
                "--community-shard-max-working-set-bytes",
                "536870912",
            ],
        ] {
            let cli = Cli::try_parse_from(&args).unwrap();
            assert!(
                !should_auto_discover_model(&cli).unwrap(),
                "{args:?} must skip default-path auto-discovery"
            );
        }
    }

    #[test]
    fn no_model_autodiscovery_rejects_conflicting_flags_at_parse_and_validation() {
        let conflicting_invocations: &[(&[&str], &str)] = &[
            (
                &["arc-node", "--no-model-autodiscovery", "--community"],
                "--community",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--model",
                    "/tmp/model.gguf",
                ],
                "--model",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--full-integer-worker",
                ],
                "--full-integer-worker",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--community-shard-worker",
                ],
                "--community-shard-worker",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--community-shard-coordinator",
                ],
                "--community-shard-coordinator",
            ),
            (
                &["arc-node", "--no-model-autodiscovery", "--tokenizer-only"],
                "--tokenizer-only",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--shard-range",
                    "0:4",
                ],
                "--shard-range",
            ),
            (
                &["arc-node", "--no-model-autodiscovery", "--shard-start", "0"],
                "--shard-start",
            ),
            (
                &["arc-node", "--no-model-autodiscovery", "--shard-end", "4"],
                "--shard-end",
            ),
            (
                &["arc-node", "--no-model-autodiscovery", "--auto-shard-join"],
                "--auto-shard-join",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--native-inference-activation",
                    "/tmp/native-activation.json",
                    "--native-inference-runtime",
                ],
                "--native-inference-runtime",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--native-inference-artifact",
                    "/tmp/native-model.gguf",
                ],
                "--native-inference-artifact",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--native-inference-activation",
                    "/tmp/native-activation.json",
                    "--native-inference-runtime",
                    "--enable-native-inference-requests",
                ],
                "--native-inference-runtime",
            ),
            (
                &[
                    "arc-node",
                    "--no-model-autodiscovery",
                    "--native-inference-activation",
                    "/tmp/native-activation.json",
                    "--native-inference-runtime",
                    "--native-inference-qualification",
                    "/tmp/native-qualification.json",
                    "--native-package-manifest",
                    "/tmp/native-manifest.json",
                    "--native-row-workers",
                    "/tmp/native-rows.json",
                    "--native-low-residency",
                ],
                "--native-inference-runtime",
            ),
        ];
        for (argv, expected_flag) in conflicting_invocations {
            let error = match Cli::try_parse_from(*argv) {
                Err(error) => error,
                Ok(_) => panic!("contradictory model-discovery flag must fail at parse time"),
            };
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict,
                "{argv:?}: {error}"
            );
            let rendered = error.to_string();
            assert!(rendered.contains("--no-model-autodiscovery"), "{rendered}");
            assert!(rendered.contains(expected_flag), "{rendered}");
        }

        let mut mutations: Vec<(&str, Cli)> = Vec::new();
        let mut with_community = parse_guarded_observer();
        with_community.community = true;
        mutations.push(("--community", with_community));
        let mut with_model = parse_guarded_observer();
        with_model.model = Some("/tmp/model.gguf".into());
        mutations.push(("--model", with_model));
        let mut with_full = parse_guarded_observer();
        with_full.full_integer_worker = true;
        mutations.push(("--full-integer-worker", with_full));
        let mut with_shard = parse_guarded_observer();
        with_shard.community_shard_worker = true;
        mutations.push(("--community-shard-worker", with_shard));
        let mut with_coord = parse_guarded_observer();
        with_coord.community_shard_coordinator = true;
        mutations.push(("--community-shard-coordinator", with_coord));
        let mut with_tokenizer = parse_guarded_observer();
        with_tokenizer.tokenizer_only = true;
        mutations.push(("--tokenizer-only", with_tokenizer));
        let mut with_range = parse_guarded_observer();
        with_range.shard_ranges.push("0:4".into());
        mutations.push(("--shard-range", with_range));
        let mut with_start = parse_guarded_observer();
        with_start.shard_start = Some(0);
        mutations.push(("--shard-start", with_start));
        let mut with_end = parse_guarded_observer();
        with_end.shard_end = Some(4);
        mutations.push(("--shard-end", with_end));
        let mut with_auto_join = parse_guarded_observer();
        with_auto_join.auto_shard_join = true;
        mutations.push(("--auto-shard-join", with_auto_join));
        let mut with_native_runtime = parse_guarded_observer();
        with_native_runtime.native_inference_runtime = true;
        mutations.push(("--native-inference-runtime", with_native_runtime));
        let mut with_native_artifact = parse_guarded_observer();
        with_native_artifact.native_inference_artifact =
            Some(PathBuf::from("/tmp/native-model.gguf"));
        mutations.push(("--native-inference-artifact", with_native_artifact));

        for (expected_flag, mutated) in mutations {
            let err = should_auto_discover_model(&mutated)
                .expect_err("validation must reject contradictory model-discovery state");
            let text = err.to_string();
            assert!(text.contains("--no-model-autodiscovery"), "{text}");
            assert!(text.contains(expected_flag), "{text}");
        }

        let mut full_cli = parse_guarded_observer();
        full_cli.full_integer_worker = true;
        let full_err =
            validate_full_integer_worker_role(&full_cli, 0, &["https://149.28.32.76".to_string()])
                .unwrap_err();
        assert!(full_err.to_string().contains("--no-model-autodiscovery"));

        let mut shard_cli = parse_guarded_observer();
        shard_cli.community_shard_worker = true;
        let shard_err =
            validate_community_shard_worker_role(&shard_cli, 0, &[], false, 1, 4).unwrap_err();
        assert!(shard_err.to_string().contains("--no-model-autodiscovery"));
    }

    #[test]
    fn no_model_autodiscovery_allows_desktop_and_headless_observer_modes() {
        let desktop_observer = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--no-community",
            "--no-model-autodiscovery",
        ])
        .unwrap();
        assert!(!should_auto_discover_model(&desktop_observer).unwrap());
        assert!(desktop_observer.model.is_none());
        assert!(desktop_observer.no_community);
        let desktop_role = early_worker_startup_role_for_cli(
            &desktop_observer,
            0,
            false,
            &rpc::RpcListen::Tcp("127.0.0.1:9944".into()),
        );
        assert!(desktop_role.is_none());

        let headless_observer = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--min-stake",
            "0",
            "--community-mode",
            "--community-rpc-url",
            "https://149.28.32.76",
            "--no-model-autodiscovery",
        ])
        .unwrap();
        assert!(!should_auto_discover_model(&headless_observer).unwrap());
        assert!(headless_observer.model.is_none());
        assert!(headless_observer.community_mode);
        assert!(!headless_observer.no_community);
        assert_eq!(
            headless_observer.community_rpc_urls,
            vec!["https://149.28.32.76".to_string()]
        );
        let headless_role = early_worker_startup_role_for_cli(
            &headless_observer,
            0,
            false,
            &rpc::RpcListen::Tcp("127.0.0.1:9090".into()),
        );
        assert!(headless_role.is_none());
        assert_eq!(
            resolve_community_networking(
                &headless_observer,
                0,
                &headless_observer.community_rpc_urls
            ),
            (true, true)
        );

        let native_activation_observer = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--no-model-autodiscovery",
            "--native-inference-activation",
            "/tmp/native-activation.json",
        ])
        .unwrap();
        assert!(!should_auto_discover_model(&native_activation_observer).unwrap());
        assert!(!native_activation_observer.native_inference_runtime);
        assert!(
            native_activation_observer
                .native_inference_artifact
                .is_none()
        );
        let native_role = early_worker_startup_role_for_cli(
            &native_activation_observer,
            0,
            false,
            &rpc::RpcListen::Tcp("127.0.0.1:9944".into()),
        );
        assert!(native_role.is_none());

        let print_migration_observer = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--no-model-autodiscovery",
            "--native-inference-activation",
            "/tmp/native-activation.json",
            "--print-migration-record",
            "--migration-activation-height",
            "100",
        ])
        .unwrap();
        assert!(!should_auto_discover_model(&print_migration_observer).unwrap());
        assert!(print_migration_observer.print_migration_record);
    }

    #[test]
    fn no_community_with_no_model_autodiscovery_disables_networking_even_with_community_rpc_urls() {
        let cli = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--no-community",
            "--no-model-autodiscovery",
            "--community-rpc-url",
            "https://149.28.32.76",
        ])
        .unwrap();
        assert!(!should_auto_discover_model(&cli).unwrap());
        assert_eq!(
            cli.community_rpc_urls,
            vec!["https://149.28.32.76".to_string()]
        );
        assert_eq!(
            resolve_community_networking(&cli, 0, &cli.community_rpc_urls),
            (false, false)
        );

        let cli_with_community_mode = Cli::try_parse_from([
            "arc-node",
            "--stake",
            "0",
            "--community-mode",
            "--no-community",
            "--no-model-autodiscovery",
            "--community-rpc-url",
            "https://149.28.32.76",
        ])
        .unwrap();
        assert!(!should_auto_discover_model(&cli_with_community_mode).unwrap());
        assert_eq!(
            resolve_community_networking(
                &cli_with_community_mode,
                0,
                &cli_with_community_mode.community_rpc_urls
            ),
            (false, false)
        );
    }
}
