use crate::paths;
use crate::types::{DataMigrationNotice, LogEntry, ModelUnavailableReason, NodeConfig};
use anyhow::Context as _;
use fs2::FileExt as _;
use sha2::{Digest as _, Sha256};
use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use zeroize::{Zeroize as _, Zeroizing};

const LOG_RING_SIZE: usize = 2000;
const GRACEFUL_STOP_TIMEOUT_SECS: u64 = 4_420;
const GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(GRACEFUL_STOP_TIMEOUT_SECS);
const FORCE_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CRASH_RESTARTS: u8 = 5;
const CRASH_RESTART_BASE_DELAY: Duration = Duration::from_secs(1);
const CRASH_RESTART_MAX_DELAY: Duration = Duration::from_secs(16);
const CRASH_RESTART_STABLE_RUNTIME: Duration = Duration::from_secs(10 * 60);
const DESKTOP_SHUTDOWN_CONTROL_DIR_NAME: &str =
    arc_crypto::secret_file::DESKTOP_SHUTDOWN_CONTROL_DIR_NAME;
pub(crate) const DESKTOP_SHUTDOWN_TOKEN_FILE_NAME: &str = "token";
const DESKTOP_SHUTDOWN_REQUEST_FILE_NAME: &str = "request";
const DESKTOP_SHUTDOWN_REQUEST_SCHEMA: &str = "arc.desktop.shutdown.v1";
const DESKTOP_LIFECYCLE_LOCK_FILE_NAME: &str =
    arc_crypto::secret_file::DESKTOP_LIFECYCLE_LOCK_FILE_NAME;
const DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME: &str =
    arc_crypto::secret_file::DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME;
pub(crate) const DESKTOP_EXECUTABLE_IDENTITY_FILE_NAME: &str = "managed-executable.path";
const DESKTOP_EXECUTABLE_IDENTITY_SCHEMA: &str = "arc.desktop.executable-path.v1";
const DESKTOP_EXECUTABLE_IDENTITY_MAX_BYTES: u64 = 32 * 1024;
const DESKTOP_SHUTDOWN_FILE_MAX_BYTES: u64 = 256;
const DESKTOP_NETWORK_IDENTITY_DIR_NAME: &str = ".arc-desktop-network";
const DESKTOP_STABLE_SEEDS_FILE_NAME: &str = "testnet-seeds.txt";
const DESKTOP_STABLE_GENESIS_FILE_NAME: &str = "genesis.toml";
const DESKTOP_NETWORK_RESOURCE_MAX_BYTES: u64 = 4 * 1024 * 1024;
const DESKTOP_SHUTDOWN_PUBLICATION_RETRIES: usize = 250;
const DESKTOP_SHUTDOWN_PUBLICATION_RETRY_DELAY: Duration = Duration::from_millis(20);
const LEGACY_VALIDATOR_SEED_MAX_BYTES: usize = 1_024;
const SHARD_MIN_AVAILABLE_RESERVE_BYTES: u64 = 4 * crate::hardware::GIB;
const SHARD_MIN_WORKING_SET_BYTES: u64 = 512 * 1024 * 1024;
const SHARD_DEFAULT_WORKER_THREADS: u32 = 1;
const SHARD_MAX_WORKER_THREADS: u32 = 64;
const REQUIRED_COMMUNITY_SHARD_WORKER_FLAGS: &[&str] = &[
    "--threads",
    "--community-shard-worker",
    "--community-shard-coordinator-url",
    "--community-shard-coordinator-id",
    "--community-shard-transaction-domain",
    "--community-shard-expected-model-id",
    "--community-shard-max-working-set-bytes",
];
const REQUIRED_OBSERVER_ISOLATION_FLAGS: &[&str] = &["--no-community", "--no-model-autodiscovery"];
const INHERITED_UNMANAGED_NODE_ENV_VARS: &[&str] = &["ARC_COMMUNITY_RPC_URLS", "ARC_MODEL_URL"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PinnedShardCoordinator {
    pub(crate) coordinator_url: &'static str,
    pub(crate) coordinator_id: &'static str,
    pub(crate) transaction_domain: &'static str,
    pub(crate) expected_model_id: &'static str,
    pub(crate) allow_insecure_for_loopback: bool,
}

pub(crate) const PRODUCTION_SHARD_COORDINATOR: Option<PinnedShardCoordinator> =
    Some(PinnedShardCoordinator {
        coordinator_url: "https://149.28.153.31",
        coordinator_id: "f521309b041da7aefc742548bdc002c31b47183aacfbbbf245ded09845d0415b",
        transaction_domain: "3b9147e44d878646caf2d0729d06bd2e082b265e0525760595bd10605f37a10f",
        expected_model_id: "934efc12a2ed8372a944e5aaedf059a8a0f42c0906f6b2f1fb3626bdeb1ffa67",
        allow_insecure_for_loopback: false,
    });

#[derive(Clone, Debug, PartialEq, Eq)]
enum ManagedComputeLaunchMode {
    Observer,
    FullIntegerWorker,
    CommunityShardWorker {
        pin: PinnedShardCoordinator,
        max_working_set_bytes: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObserverIsolationCapabilities {
    Guarded,
    LegacyDurabilityRecovery {
        supports_no_community: bool,
        supports_no_model_autodiscovery: bool,
    },
}

impl ObserverIsolationCapabilities {
    fn append_args(self, cmd: &mut Command) {
        match self {
            Self::Guarded => {
                for &flag in REQUIRED_OBSERVER_ISOLATION_FLAGS {
                    cmd.arg(flag);
                }
            }
            Self::LegacyDurabilityRecovery {
                supports_no_community,
                supports_no_model_autodiscovery,
            } => {
                if supports_no_community {
                    cmd.arg("--no-community");
                }
                if supports_no_model_autodiscovery {
                    cmd.arg("--no-model-autodiscovery");
                }
            }
        }
    }

    fn legacy_recovery_warning(self, binary: &Path) -> Option<String> {
        let (supports_no_community, supports_no_model_autodiscovery) = match self {
            Self::Guarded => return None,
            Self::LegacyDurabilityRecovery {
                supports_no_community,
                supports_no_model_autodiscovery,
            } => (supports_no_community, supports_no_model_autodiscovery),
        };
        let mut missing = Vec::new();
        if !supports_no_community {
            missing.push("--no-community");
        }
        if !supports_no_model_autodiscovery {
            missing.push("--no-model-autodiscovery");
        }
        let residual = match (supports_no_community, supports_no_model_autodiscovery) {
            (false, false) => {
                "residual legacy default-path model auto-discovery and community registration remain possible"
            }
            (true, false) => "residual legacy default-path model auto-discovery remains possible",
            (false, true) => "residual legacy community registration remains possible",
            (true, true) => return None,
        };
        Some(format!(
            "captured legacy recovery arc-node at {} lacks {} for observer isolation; proceeding with durability recovery only while scrubbing ARC_COMMUNITY_RPC_URLS and ARC_MODEL_URL ({residual} until recovery completes and arc-node is updated)",
            binary.display(),
            missing.join(", "),
        ))
    }

    fn spawn_log_label(self) -> &'static str {
        match self {
            Self::Guarded
            | Self::LegacyDurabilityRecovery {
                supports_no_community: true,
                supports_no_model_autodiscovery: true,
            } => "--no-community --no-model-autodiscovery (observer, no --model)",
            Self::LegacyDurabilityRecovery {
                supports_no_community: true,
                supports_no_model_autodiscovery: false,
            } => {
                "--no-community (legacy durability recovery observer, unguarded model autodiscovery)"
            }
            Self::LegacyDurabilityRecovery {
                supports_no_community: false,
                supports_no_model_autodiscovery: true,
            } => {
                "--no-model-autodiscovery (legacy durability recovery observer, unguarded community networking)"
            }
            Self::LegacyDurabilityRecovery {
                supports_no_community: false,
                supports_no_model_autodiscovery: false,
            } => {
                "(legacy durability recovery observer, unguarded community networking and model autodiscovery)"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedComputeLaunch {
    Observer(ObserverIsolationCapabilities),
    FullIntegerWorker,
    CommunityShardWorker {
        pin: PinnedShardCoordinator,
        max_working_set_bytes: u64,
    },
}

impl ResolvedComputeLaunch {
    fn legacy_recovery_warning(self, binary: &Path) -> Option<String> {
        match self {
            Self::Observer(isolation) => isolation.legacy_recovery_warning(binary),
            Self::FullIntegerWorker | Self::CommunityShardWorker { .. } => None,
        }
    }
}

pub(crate) fn refresh_process_command_metadata(system: &mut sysinfo::System) {
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::new()
            .with_exe(sysinfo::UpdateKind::OnlyIfNotSet)
            .with_cmd(sysinfo::UpdateKind::OnlyIfNotSet)
            .with_cwd(sysinfo::UpdateKind::OnlyIfNotSet),
    );
}

fn worker_control_now_ms() -> anyhow::Result<u64> {
    Ok(u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis(),
    )?)
}

struct DesktopShutdownControl {
    data_dir: PathBuf,
    token_file: PathBuf,
    request_file: PathBuf,
    #[cfg_attr(not(windows), allow(dead_code))]
    token: Zeroizing<String>,
    receipt_executable: Option<PathBuf>,
    receipt_genesis: Option<PathBuf>,
    receipt_nonce: Option<[u8; 32]>,
}

pub struct ManagedLifecycleLock {
    data_dir: PathBuf,
    owner_lock: ManagedLifecycleOwnerLock,
    namespace_guard: Option<arc_crypto::secret_file::PrivateDirectoryNamespaceLock>,
    namespace_prepared: bool,
    session_nonce: Option<[u8; 32]>,
}

struct ManagedLifecycleOwnerLock {
    file: std::fs::File,
    locked: bool,
}

impl ManagedLifecycleOwnerLock {
    fn acquire(file: std::fs::File) -> std::io::Result<Self> {
        file.try_lock_exclusive()?;
        Ok(Self { file, locked: true })
    }

    fn release(mut self) -> std::io::Result<()> {
        fs2::FileExt::unlock(&self.file)?;
        self.locked = false;
        Ok(())
    }
}

impl Drop for ManagedLifecycleOwnerLock {
    fn drop(&mut self) {
        if !self.locked {
            return;
        }
        if let Err(error) = fs2::FileExt::unlock(&self.file) {
            tracing::error!(%error, "failed to release managed desktop lifecycle ownership");
        }
    }
}

#[derive(Clone)]
struct ExactLaunchFile {
    path: PathBuf,
    sha256: [u8; 32],
}

impl ExactLaunchFile {
    fn capture(path: &Path, name: &str) -> anyhow::Result<Self> {
        let path = path.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize managed launch {name} {}",
                path.display()
            )
        })?;
        anyhow::ensure!(
            std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()),
            "managed launch {name} is not a regular file: {}",
            path.display()
        );
        Ok(Self {
            sha256: regular_file_sha256(&path)
                .with_context(|| format!("cannot hash managed launch {name} {}", path.display()))?,
            path,
        })
    }

    fn verify(&self, name: &str) -> anyhow::Result<PathBuf> {
        let path = self.path.canonicalize().with_context(|| {
            format!(
                "previously running managed-node {name} is unavailable: {}",
                self.path.display()
            )
        })?;
        anyhow::ensure!(
            path == self.path,
            "previously running managed-node {name} path changed"
        );
        anyhow::ensure!(
            std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()),
            "previously running managed-node {name} is not a regular file"
        );
        anyhow::ensure!(
            regular_file_sha256(&path)? == self.sha256,
            "previously running managed-node {name} bytes changed during the update attempt"
        );
        Ok(path)
    }
}

#[derive(Clone)]
struct ManagedLaunchPlan {
    config: NodeConfig,
    validator_keyfile: ExactLaunchFile,
    binary: ExactLaunchFile,
    seeds: ExactLaunchFile,
    genesis: ExactLaunchFile,
    dropped_model: Option<String>,
    compute_mode: ManagedComputeLaunchMode,
}

impl ManagedLaunchPlan {
    fn capture(
        config: &NodeConfig,
        validator_keyfile: &Path,
        binary: &Path,
        resources: &TestnetResources,
    ) -> anyhow::Result<Self> {
        let (seeds, genesis) = required_testnet_resources(resources)?;
        let compute_mode = if config.role == "worker" && config.model_path.is_some() {
            ManagedComputeLaunchMode::FullIntegerWorker
        } else {
            ManagedComputeLaunchMode::Observer
        };
        Ok(Self {
            config: config.clone(),
            validator_keyfile: ExactLaunchFile::capture(validator_keyfile, "validator key")?,
            binary: ExactLaunchFile::capture(binary, "executable")?,
            seeds: ExactLaunchFile::capture(seeds, "seed identity")?,
            genesis: ExactLaunchFile::capture(genesis, "genesis identity")?,
            dropped_model: None,
            compute_mode,
        })
    }

    fn with_compute_mode(mut self, compute_mode: ManagedComputeLaunchMode) -> Self {
        self.compute_mode = compute_mode;
        self
    }

    fn resume_compute_mode(&self) -> Option<&ManagedComputeLaunchMode> {
        if self.dropped_model.is_some()
            && matches!(self.compute_mode, ManagedComputeLaunchMode::Observer)
        {
            None
        } else {
            Some(&self.compute_mode)
        }
    }

    fn verify(
        &self,
        lifecycle_lock: &ManagedLifecycleLock,
    ) -> anyhow::Result<(PathBuf, PathBuf, TestnetResources)> {
        let data_dir = resolve_data_dir(&self.config.data_dir)
            .canonicalize()
            .context("cannot canonicalize the previously running managed-node data directory")?;
        lifecycle_lock.ensure_data_dir(&data_dir)?;
        let validator_keyfile = self.validator_keyfile.verify("validator key")?;
        let binary = self.binary.verify("executable")?;
        let seeds_file = self.seeds.verify("seed identity")?;
        let genesis_file = self.genesis.verify("genesis identity")?;
        Ok((
            validator_keyfile,
            binary,
            TestnetResources {
                seeds_file: Some(seeds_file),
                genesis_file: Some(genesis_file),
            },
        ))
    }
}

fn regular_file_sha256(path: &Path) -> anyhow::Result<[u8; 32]> {
    let mut file = std::fs::File::open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "file is not regular");
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher.finalize().into())
}

impl ManagedLifecycleLock {
    fn ensure_data_dir(&self, data_dir: &Path) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.data_dir == data_dir,
            "managed lifecycle lock does not belong to data directory {}",
            data_dir.display()
        );
        anyhow::ensure!(
            self.namespace_prepared && self.session_nonce.is_some(),
            "managed data-directory namespace has not completed its durability barrier"
        );
        Ok(())
    }

    fn session_nonce(&self) -> anyhow::Result<&[u8; 32]> {
        self.session_nonce.as_ref().ok_or_else(|| {
            anyhow::anyhow!("managed lifecycle lease has no prepared desktop handoff nonce")
        })
    }
}

fn has_exact_lifecycle_namespace_proof(
    data_dir: &Path,
    session_nonce: &[u8; 32],
) -> anyhow::Result<bool> {
    arc_crypto::secret_file::has_exact_desktop_lifecycle_namespace_proof(data_dir, session_nonce)
        .with_context(|| {
            format!(
                "cannot validate managed lifecycle namespace proof beneath {}",
                data_dir.display()
            )
        })
}

pub(crate) fn validate_configured_directory_ancestry_no_link(path: &Path) -> anyhow::Result<()> {
    let mut ancestors = path.ancestors().collect::<Vec<_>>();
    ancestors.reverse();
    for ancestor in ancestors {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                #[cfg(windows)]
                let is_link = {
                    use std::os::windows::fs::MetadataExt as _;
                    metadata.file_attributes()
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                        != 0
                };
                #[cfg(not(windows))]
                let is_link = metadata.file_type().is_symlink();
                anyhow::ensure!(
                    !is_link && metadata.is_dir(),
                    "managed data-directory ancestry contains a linked/non-directory component: {}",
                    ancestor.display()
                );
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot inspect managed data-directory ancestry component {}",
                        ancestor.display()
                    )
                });
            }
        }
    }
    Ok(())
}

fn is_managed_default_data_namespace(data_dir: &Path, managed_root: &Path) -> bool {
    let expected = managed_root.join("data-v3");
    if data_dir == expected {
        return true;
    }
    let Some(data_leaf) = data_dir.file_name() else {
        return false;
    };
    #[cfg(windows)]
    let same_leaf = data_leaf.to_string_lossy().to_uppercase() == "DATA-V3";
    #[cfg(not(windows))]
    let same_leaf = data_leaf == std::ffi::OsStr::new("data-v3");
    if !same_leaf {
        return false;
    }
    let Some(data_parent) = data_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    else {
        return false;
    };
    arc_crypto::secret_file::same_private_directory_namespace(data_parent, managed_root)
        .unwrap_or(false)
}

fn prepare_first_launch_managed_root_at(
    data_dir: &Path,
    managed_root: &Path,
) -> anyhow::Result<Option<arc_crypto::secret_file::PrivateDirectoryNamespaceLock>> {
    if !is_managed_default_data_namespace(data_dir, managed_root) {
        return Ok(None);
    }
    match std::fs::symlink_metadata(managed_root) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
                "managed ARC root is not a regular non-link directory: {}",
                managed_root.display()
            );
            match std::fs::symlink_metadata(data_dir) {
                Ok(_) => return Ok(None),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(managed_root)
            .with_context(|| {
                format!(
                    "cannot lock first-launch ARC root namespace {}",
                    managed_root.display()
                )
            })?;
    namespace_lock.restore_interrupted().with_context(|| {
        format!(
            "cannot restore interrupted first-launch ARC root {}",
            managed_root.display()
        )
    })?;

    match std::fs::symlink_metadata(managed_root) {
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
                "managed ARC root is not a regular non-link directory: {}",
                managed_root.display()
            );
            arc_crypto::secret_file::secure_private_directory(managed_root)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            arc_crypto::secret_file::secure_private_directory(managed_root)?;
        }
        Err(error) => return Err(error.into()),
    }
    match std::fs::symlink_metadata(data_dir) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            namespace_lock.rebarrier_existing().with_context(|| {
                format!(
                    "cannot durably publish first-launch ARC root {}",
                    managed_root.display()
                )
            })?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(Some(namespace_lock))
}

#[derive(Debug, thiserror::Error)]
#[error("ARC is already open on this computer.")]
pub struct ManagedLifecycleContention;

fn lifecycle_lock_error(error: std::io::Error) -> anyhow::Error {
    if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
        ManagedLifecycleContention.into()
    } else {
        anyhow::anyhow!("cannot acquire the managed node lifecycle lock: {error}")
    }
}

fn is_managed_lifecycle_contention(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<ManagedLifecycleContention>())
}

pub fn probe_existing_managed_lifecycle_owner(configured_data_dir: &str) -> anyhow::Result<()> {
    let data_dir = resolve_data_dir(configured_data_dir);
    validate_configured_directory_ancestry_no_link(&data_dir)?;
    let owner_path = data_dir
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
    let file = match arc_crypto::secret_file::open_private_read_write(&owner_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    file.try_lock_exclusive().map_err(lifecycle_lock_error)?;
    fs2::FileExt::unlock(&file)?;
    Ok(())
}

pub fn acquire_managed_lifecycle_lock(
    configured_data_dir: &str,
) -> anyhow::Result<ManagedLifecycleLock> {
    refresh_managed_lifecycle_namespace(acquire_managed_lifecycle_lock_for_reconciliation(
        configured_data_dir,
    )?)
}

fn acquire_managed_lifecycle_lock_for_reconciliation(
    configured_data_dir: &str,
) -> anyhow::Result<ManagedLifecycleLock> {
    let data_dir = resolve_data_dir(configured_data_dir);
    validate_configured_directory_ancestry_no_link(&data_dir)?;
    let _managed_root_namespace_lock =
        prepare_first_launch_managed_root_at(&data_dir, &paths::arc_home())?;
    let data_parent = data_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_parent = data_parent.canonicalize().with_context(|| {
        format!(
            "managed data-directory parent {} must already exist; the installer or operator must create it before node start",
            data_parent.display()
        )
    })?;
    anyhow::ensure!(
        canonical_parent.is_dir(),
        "managed data-directory parent is not a directory: {}",
        data_parent.display()
    );
    let data_namespace_lock = arc_crypto::secret_file::acquire_private_directory_namespace_lock(
        &data_dir,
    )
    .with_context(|| {
        format!(
            "cannot lock managed data-directory namespace {}",
            data_dir.display()
        )
    })?;
    data_namespace_lock.restore_interrupted().with_context(|| {
        format!(
            "cannot restore interrupted managed data-directory namespace {}",
            data_dir.display()
        )
    })?;
    arc_crypto::secret_file::secure_private_directory_tree(&data_dir).with_context(|| {
        format!(
            "cannot durably secure managed data directory before lifecycle lock: {}",
            data_dir.display()
        )
    })?;
    let data_dir = data_dir.canonicalize()?;
    let locked_target = data_namespace_lock.target();
    let same_namespace = data_dir == locked_target
        || arc_crypto::secret_file::same_private_directory_namespace(&data_dir, locked_target)?;
    anyhow::ensure!(
        same_namespace,
        "managed data directory resolved outside its locked namespace: {}",
        data_dir.display()
    );
    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let control_namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(&control_dir)
            .with_context(|| {
                format!(
                    "cannot lock managed shutdown-control namespace {}",
                    control_dir.display()
                )
            })?;
    control_namespace_lock
        .restore_interrupted()
        .with_context(|| {
            format!(
                "cannot restore interrupted managed shutdown-control namespace {}",
                control_dir.display()
            )
        })?;
    arc_crypto::secret_file::secure_private_directory_tree(&control_dir)?;
    let _ = has_exact_lifecycle_namespace_proof(&data_dir, &[0u8; 32])?;
    drop(control_namespace_lock);

    let lock_path = control_dir.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME);
    arc_crypto::secret_file::durably_publish_new_private(
        &lock_path,
        b"arc.desktop.lifecycle-lock.v1\n",
    )?;
    let owner_path = control_dir.join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
    arc_crypto::secret_file::durably_publish_new_private(
        &owner_path,
        arc_crypto::secret_file::desktop_lifecycle_owner_lock_payload(),
    )?;
    let file = arc_crypto::secret_file::open_private_read_write(&owner_path)?;
    let owner_lock = ManagedLifecycleOwnerLock::acquire(file).map_err(lifecycle_lock_error)?;
    Ok(ManagedLifecycleLock {
        data_dir,
        owner_lock,
        namespace_guard: Some(data_namespace_lock),
        namespace_prepared: false,
        session_nonce: None,
    })
}

fn retire_legacy_lifecycle_namespace_proofs(control_dir: &Path) -> anyhow::Result<()> {
    for file_name in ["lifecycle.namespace-proof", "lifecycle.namespace-proof.v2"] {
        let path = control_dir.join(file_name);
        arc_crypto::secret_file::durably_replace_private(
            &path,
            b"arc.desktop.lifecycle-namespace.retired-by-v3\n",
        )
        .with_context(|| {
            format!(
                "cannot install lifecycle namespace downgrade tombstone {}",
                path.display()
            )
        })?;
    }
    Ok(())
}

fn refresh_managed_lifecycle_namespace(
    mut lifecycle_lock: ManagedLifecycleLock,
) -> anyhow::Result<ManagedLifecycleLock> {
    let data_dir = lifecycle_lock.data_dir.clone();
    let data_namespace_lock = match lifecycle_lock.namespace_guard.take() {
        Some(guard) => guard,
        None => arc_crypto::secret_file::acquire_private_directory_namespace_lock(&data_dir)
            .with_context(|| {
                format!(
                    "cannot lock managed data-directory namespace {} for refresh",
                    data_dir.display()
                )
            })?,
    };
    data_namespace_lock.restore_interrupted().with_context(|| {
        format!(
            "cannot restore interrupted managed data-directory namespace {}",
            data_dir.display()
        )
    })?;
    let locked_target = data_namespace_lock.target();
    anyhow::ensure!(
        data_dir == locked_target
            || arc_crypto::secret_file::same_private_directory_namespace(&data_dir, locked_target,)?,
        "managed lifecycle lease resolved outside its locked namespace: {}",
        data_dir.display()
    );

    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let control_namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(&control_dir)
            .with_context(|| {
                format!(
                    "cannot lock managed shutdown-control namespace {} for refresh",
                    control_dir.display()
                )
            })?;
    control_namespace_lock.restore_interrupted()?;
    arc_crypto::secret_file::secure_private_directory_tree(&control_dir)?;
    let _ = has_exact_lifecycle_namespace_proof(&data_dir, &[0u8; 32])?;

    let node_lock_path = data_dir.join(".arc-node.lock");
    match arc_crypto::secret_file::open_owned_private_read_write_repairing(&node_lock_path) {
        Ok(node_lock) => {
            node_lock.try_lock_exclusive().map_err(|error| {
                anyhow::anyhow!(
                    "managed node still owns {} after detached-process reconciliation: {error}",
                    node_lock_path.display()
                )
            })?;
            fs2::FileExt::unlock(&node_lock)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    lifecycle_lock
        .owner_lock
        .release()
        .context("cannot release provisional desktop lifecycle lock before namespace refresh")?;
    control_namespace_lock
        .rebarrier_existing()
        .with_context(|| {
            format!(
                "cannot rebarrier managed shutdown-control namespace {}",
                control_dir.display()
            )
        })?;
    drop(control_namespace_lock);
    data_namespace_lock.rebarrier_existing().with_context(|| {
        format!(
            "cannot rebarrier managed data-directory namespace {}",
            data_dir.display()
        )
    })?;

    let mut session_nonce = [0u8; 32];
    {
        use rand::RngCore as _;
        rand::rngs::OsRng.fill_bytes(&mut session_nonce);
    }
    let proof_path = arc_crypto::secret_file::desktop_lifecycle_namespace_proof_path(&data_dir)?;
    let proof =
        arc_crypto::secret_file::desktop_lifecycle_namespace_proof(&data_dir, &session_nonce)?;
    arc_crypto::secret_file::durably_replace_private(&proof_path, &proof).with_context(|| {
        format!(
            "cannot durably refresh managed lifecycle namespace proof {}",
            proof_path.display()
        )
    })?;
    anyhow::ensure!(
        has_exact_lifecycle_namespace_proof(&data_dir, &session_nonce)?,
        "managed lifecycle namespace proof disappeared during refresh: {}",
        proof_path.display()
    );
    retire_legacy_lifecycle_namespace_proofs(&control_dir)?;

    let lock_path = control_dir.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME);
    arc_crypto::secret_file::durably_replace_private(
        &lock_path,
        &arc_crypto::secret_file::desktop_lifecycle_lock_payload(&session_nonce),
    )?;
    let owner_path = control_dir.join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
    arc_crypto::secret_file::durably_replace_private(
        &owner_path,
        arc_crypto::secret_file::desktop_lifecycle_owner_lock_payload(),
    )?;
    let file = arc_crypto::secret_file::open_private_read_write(&owner_path)?;
    let owner_lock = ManagedLifecycleOwnerLock::acquire(file).map_err(|error| {
        anyhow::anyhow!(
            "managed lifecycle ownership changed during namespace refresh for {}: {error}",
            data_dir.display()
        )
    })?;
    drop(data_namespace_lock);
    Ok(ManagedLifecycleLock {
        data_dir,
        owner_lock,
        namespace_guard: None,
        namespace_prepared: true,
        session_nonce: Some(session_nonce),
    })
}

impl DesktopShutdownControl {
    fn token_bytes(&self) -> anyhow::Result<[u8; 32]> {
        let decoded = Zeroizing::new(
            hex::decode(self.token.as_str())
                .context("desktop shutdown control token is not valid hexadecimal")?,
        );
        anyhow::ensure!(
            decoded.len() == 32,
            "desktop shutdown control token has an invalid length"
        );
        let mut token = [0u8; 32];
        token.copy_from_slice(&decoded);
        Ok(token)
    }

    fn arm_receipt(&mut self, executable: &Path, genesis: &Path) -> anyhow::Result<()> {
        let token = self.token_bytes()?;
        let arm = arc_crypto::secret_file::arm_desktop_shutdown_receipt(
            &self.data_dir,
            &token,
            executable,
            genesis,
        )
        .context("failed to durably arm the managed-node shutdown receipt")?;
        self.receipt_executable = Some(executable.canonicalize()?);
        self.receipt_genesis = Some(genesis.canonicalize()?);
        self.receipt_nonce = Some(arm.nonce);
        Ok(())
    }

    fn bind_receipt_identity(&mut self, executable: &Path, genesis: &Path) -> anyhow::Result<()> {
        self.receipt_executable = Some(executable.canonicalize()?);
        self.receipt_genesis = Some(genesis.canonicalize()?);
        self.receipt_nonce = arc_crypto::secret_file::load_desktop_shutdown_receipt_nonce(
            &self.data_dir,
            &self.token_bytes()?,
            executable,
            genesis,
        )
        .context("failed to validate an inherited managed-node shutdown receipt")?;
        Ok(())
    }

    fn validate_armed_receipt(&self) -> anyhow::Result<bool> {
        let executable = self
            .receipt_executable
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no executable binding"))?;
        let genesis = self
            .receipt_genesis
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no genesis binding"))?;
        let nonce = self
            .receipt_nonce
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no request nonce"))?;
        arc_crypto::secret_file::validate_desktop_shutdown_receipt(
            &self.data_dir,
            &self.token_bytes()?,
            nonce,
            executable,
            genesis,
        )
        .context("failed to validate the managed-node shutdown receipt")
    }

    fn validate_clean_ack(&self) -> anyhow::Result<bool> {
        let executable = self
            .receipt_executable
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no executable binding"))?;
        let genesis = self
            .receipt_genesis
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no genesis binding"))?;
        let nonce = self
            .receipt_nonce
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no request nonce"))?;
        arc_crypto::secret_file::validate_desktop_shutdown_ack(
            &self.data_dir,
            &self.token_bytes()?,
            nonce,
            executable,
            genesis,
        )
        .context("failed to validate the managed-node clean shutdown ACK")
    }

    fn consume_clean_ack(&self) -> anyhow::Result<()> {
        let executable = self
            .receipt_executable
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no executable binding"))?;
        let genesis = self
            .receipt_genesis
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no genesis binding"))?;
        let nonce = self
            .receipt_nonce
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no request nonce"))?;
        arc_crypto::secret_file::consume_desktop_shutdown_ack(
            &self.data_dir,
            &self.token_bytes()?,
            nonce,
            executable,
            genesis,
        )
        .context("failed to consume the exact clean shutdown ACK/marker pair")
    }

    fn ensure_receipt_armed(&mut self) -> anyhow::Result<()> {
        let executable = self
            .receipt_executable
            .clone()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no executable binding"))?;
        let genesis = self
            .receipt_genesis
            .clone()
            .ok_or_else(|| anyhow::anyhow!("managed shutdown receipt has no genesis binding"))?;
        self.arm_receipt(&executable, &genesis)
    }
}

#[cfg(windows)]
fn same_desktop_shutdown_control(
    left: &DesktopShutdownControl,
    right: &DesktopShutdownControl,
) -> anyhow::Result<bool> {
    let left_token = left.token_bytes()?;
    let right_token = right.token_bytes()?;
    let token_matches = left_token
        .iter()
        .zip(right_token.iter())
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0;
    Ok(token_matches
        && left.data_dir == right.data_dir
        && left.token_file == right.token_file
        && left.receipt_executable == right.receipt_executable
        && left.receipt_genesis == right.receipt_genesis
        && left.receipt_nonce == right.receipt_nonce)
}

#[derive(Clone)]
struct LegacyWindowsStopContext {
    data_dir: PathBuf,
    validator_seed: Zeroizing<String>,
    seeds_file: PathBuf,
    genesis_file: PathBuf,
    allowed_port_pairs: Vec<(u16, u16)>,
    model_path: Option<PathBuf>,
    worker_mode: bool,
}

fn read_private_shutdown_request(path: &Path) -> std::io::Result<Zeroizing<String>> {
    let mut file = arc_crypto::secret_file::open_private(path)?;
    if file.metadata()?.len() > DESKTOP_SHUTDOWN_FILE_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "private shutdown capability exceeds its bounded size",
        ));
    }
    let mut text = String::new();
    std::io::Read::by_ref(&mut file)
        .take(DESKTOP_SHUTDOWN_FILE_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > DESKTOP_SHUTDOWN_FILE_MAX_BYTES {
        text.zeroize();
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "private shutdown capability exceeds its bounded size",
        ));
    }
    Ok(Zeroizing::new(text))
}

fn read_private_hex_token(path: &Path) -> std::io::Result<Zeroizing<String>> {
    let mut text = read_private_shutdown_request(path)?;
    let token = Zeroizing::new(text.trim().to_string());
    text.zeroize();
    if token.len() != 64 || hex::decode(token.as_str()).map_or(true, |bytes| bytes.len() != 32) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "private shutdown capability must contain exactly 32 hexadecimal bytes",
        ));
    }
    Ok(token)
}

fn read_desktop_shutdown_control(token_file: &Path) -> anyhow::Result<DesktopShutdownControl> {
    let control_dir = token_file
        .parent()
        .ok_or_else(|| anyhow::anyhow!("desktop shutdown token has no parent directory"))?;
    arc_crypto::secret_file::validate_private_directory(control_dir).map_err(|error| {
        anyhow::anyhow!(
            "desktop shutdown control directory is not private {}: {error}",
            control_dir.display()
        )
    })?;
    if token_file.file_name() != Some(std::ffi::OsStr::new(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME)) {
        anyhow::bail!("desktop shutdown token has an unexpected filename");
    }
    if control_dir.file_name() != Some(std::ffi::OsStr::new(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)) {
        anyhow::bail!("desktop shutdown token is outside the named control directory");
    }
    let token = read_private_hex_token(token_file).map_err(|error| {
        anyhow::anyhow!(
            "cannot open private desktop shutdown token {}: {error}",
            token_file.display()
        )
    })?;
    let request_file = token_file
        .parent()
        .ok_or_else(|| anyhow::anyhow!("desktop shutdown token has no parent directory"))?
        .join(DESKTOP_SHUTDOWN_REQUEST_FILE_NAME);
    let data_dir = control_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("desktop shutdown control has no data-directory parent"))?
        .canonicalize()
        .context("cannot canonicalize desktop shutdown data directory")?;
    Ok(DesktopShutdownControl {
        data_dir,
        token_file: token_file.to_path_buf(),
        request_file,
        token,
        receipt_executable: None,
        receipt_genesis: None,
        receipt_nonce: None,
    })
}

fn prepare_desktop_shutdown_control(data_dir: &Path) -> anyhow::Result<DesktopShutdownControl> {
    let data_dir = data_dir.canonicalize().map_err(|error| {
        anyhow::anyhow!(
            "cannot canonicalize desktop node data directory {}: {error}",
            data_dir.display()
        )
    })?;
    let control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    arc_crypto::secret_file::secure_private_directory_tree(&control_dir).map_err(|error| {
        anyhow::anyhow!(
            "cannot secure desktop shutdown control directory {}: {error}",
            control_dir.display()
        )
    })?;
    let token_file = control_dir.join(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
    if !token_file.exists() {
        use rand::RngCore as _;
        let mut token_bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut token_bytes);
        let mut token_hex = Zeroizing::new(format!("{}\n", hex::encode(token_bytes)));
        token_bytes.fill(0);
        let publication =
            arc_crypto::secret_file::durably_publish_new_private(&token_file, token_hex.as_bytes());
        token_hex.as_mut_str().zeroize();
        publication.map_err(|error| {
            anyhow::anyhow!(
                "cannot durably publish private desktop shutdown token {}: {error}",
                token_file.display()
            )
        })?;
    }
    read_desktop_shutdown_control(&token_file)
}

fn managed_executable_identity_file(data_dir: &Path) -> PathBuf {
    data_dir
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(DESKTOP_EXECUTABLE_IDENTITY_FILE_NAME)
}

fn persist_managed_executable_identity(
    data_dir: &Path,
    executable: &Path,
) -> anyhow::Result<PathBuf> {
    let executable = executable.canonicalize().with_context(|| {
        format!(
            "cannot canonicalize managed arc-node executable {}",
            executable.display()
        )
    })?;
    let path = executable.to_str().ok_or_else(|| {
        anyhow::anyhow!(
            "managed arc-node executable path is not valid UTF-8 and cannot be persisted safely"
        )
    })?;
    let payload = format!(
        "{DESKTOP_EXECUTABLE_IDENTITY_SCHEMA}\npath_utf8_hex={}\n",
        hex::encode(path.as_bytes())
    );
    anyhow::ensure!(
        payload.len() as u64 <= DESKTOP_EXECUTABLE_IDENTITY_MAX_BYTES,
        "managed arc-node executable identity exceeds its bounded size"
    );
    let identity_file = managed_executable_identity_file(data_dir);
    arc_crypto::secret_file::durably_replace_private(&identity_file, payload.as_bytes())
        .with_context(|| {
            format!(
                "cannot durably persist managed arc-node executable identity {}",
                identity_file.display()
            )
        })?;
    Ok(executable)
}

fn load_managed_executable_identity(data_dir: &Path) -> anyhow::Result<PathBuf> {
    let identity_file = managed_executable_identity_file(data_dir);
    let mut file = arc_crypto::secret_file::open_private(&identity_file).with_context(|| {
        format!(
            "managed-node recovery fence exists but exact executable identity {} is unavailable",
            identity_file.display()
        )
    })?;
    anyhow::ensure!(
        file.metadata()?.len() <= DESKTOP_EXECUTABLE_IDENTITY_MAX_BYTES,
        "managed arc-node executable identity exceeds its bounded size"
    );
    let mut payload = String::new();
    std::io::Read::by_ref(&mut file)
        .take(DESKTOP_EXECUTABLE_IDENTITY_MAX_BYTES + 1)
        .read_to_string(&mut payload)?;
    anyhow::ensure!(
        payload.len() as u64 <= DESKTOP_EXECUTABLE_IDENTITY_MAX_BYTES,
        "managed arc-node executable identity exceeds its bounded size"
    );
    let mut lines = payload.lines();
    anyhow::ensure!(
        lines.next() == Some(DESKTOP_EXECUTABLE_IDENTITY_SCHEMA),
        "managed arc-node executable identity has an invalid schema"
    );
    let encoded = lines
        .next()
        .and_then(|line| line.strip_prefix("path_utf8_hex="))
        .ok_or_else(|| anyhow::anyhow!("managed arc-node executable identity omits its path"))?;
    anyhow::ensure!(
        lines.next().is_none(),
        "managed arc-node executable identity contains unexpected fields"
    );
    let decoded = hex::decode(encoded)
        .map_err(|_| anyhow::anyhow!("managed arc-node executable identity is not hexadecimal"))?;
    let path = std::str::from_utf8(&decoded)
        .map_err(|_| anyhow::anyhow!("managed arc-node executable identity is not UTF-8"))?;
    let path = PathBuf::from(path);
    anyhow::ensure!(
        path.is_absolute(),
        "managed arc-node executable identity is not absolute"
    );
    path.canonicalize().with_context(|| {
        format!(
            "cannot recover exact receipt-bound arc-node executable {}",
            path.display()
        )
    })
}

#[cfg_attr(not(windows), allow(dead_code))]
fn write_desktop_shutdown_request(
    control: &DesktopShutdownControl,
    target_pid: u32,
) -> anyhow::Result<()> {
    let nonce = control
        .receipt_nonce
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("desktop shutdown receipt was not armed"))?;
    let request = Zeroizing::new(format!(
        "{DESKTOP_SHUTDOWN_REQUEST_SCHEMA}\npid={target_pid}\ntoken={}\nnonce={}\n",
        control.token.as_str(),
        hex::encode(nonce),
    ));
    for attempt in 0..DESKTOP_SHUTDOWN_PUBLICATION_RETRIES {
        let temporary_file = control.request_file.with_file_name(format!(
            ".request.{}.{}.tmp",
            std::process::id(),
            uuid_like()
        ));
        let mut file =
            arc_crypto::secret_file::create_new_private(&temporary_file).map_err(|error| {
                anyhow::anyhow!(
                    "cannot create private desktop shutdown request staging file {}: {error}",
                    temporary_file.display()
                )
            })?;
        if let Err(error) = file
            .write_all(request.as_bytes())
            .and_then(|_| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&temporary_file);
            return Err(anyhow::anyhow!(
                "cannot persist private desktop shutdown request {}: {error}",
                temporary_file.display()
            ));
        }
        drop(file);

        match std::fs::hard_link(&temporary_file, &control.request_file) {
            Ok(()) => {
                arc_crypto::secret_file::sync_parent_directory(&control.request_file)?;
                let _ = std::fs::remove_file(&temporary_file);
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = std::fs::remove_file(&temporary_file);
                match read_private_shutdown_request(&control.request_file) {
                    Ok(existing) if existing.as_str() == request.as_str() => return Ok(()),
                    Ok(existing) => {
                        let existing_token = existing
                            .lines()
                            .nth(2)
                            .and_then(|line| line.strip_prefix("token="));
                        if existing_token != Some(control.token.as_str()) {
                            anyhow::bail!(
                                "existing private desktop shutdown request is not authenticated by this control capability"
                            );
                        }
                    }
                    Err(error)
                        if !matches!(
                            error.kind(),
                            std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::InvalidData
                        ) =>
                    {
                        return Err(anyhow::anyhow!(
                            "cannot validate existing private desktop shutdown request {}: {error}",
                            control.request_file.display()
                        ));
                    }
                    Err(_) => {}
                }
            }
            Err(error) => {
                let _ = std::fs::remove_file(&temporary_file);
                return Err(anyhow::anyhow!(
                    "cannot atomically publish private desktop shutdown request {}: {error}",
                    control.request_file.display()
                ));
            }
        }
        if attempt + 1 < DESKTOP_SHUTDOWN_PUBLICATION_RETRIES {
            std::thread::sleep(DESKTOP_SHUTDOWN_PUBLICATION_RETRY_DELAY);
        }
    }
    anyhow::bail!("private desktop shutdown request publication did not settle")
}

#[derive(Clone, Debug, Default)]
struct StopSummary {
    stopped: usize,
    forced: usize,
    gone_unproven: usize,
}

struct StopLifecycleOutcome {
    lifecycle_lock: Option<ManagedLifecycleLock>,
    stopped: usize,
}

fn finish_legacy_reconciliation(
    slot: &mut Option<LegacyWindowsStopContext>,
    attempted: Option<LegacyWindowsStopContext>,
    result: anyhow::Result<StopSummary>,
) -> anyhow::Result<StopSummary> {
    match result {
        Ok(summary) => Ok(summary),
        Err(error) => {
            *slot = attempted;
            Err(error)
        }
    }
}

#[derive(Clone, Debug)]
struct ChildStopOutcome {
    forced_reason: Option<String>,
}

#[derive(Debug)]
struct ManagedDurabilityRecoveryRequired {
    reason: String,
}

impl std::fmt::Display for ManagedDurabilityRecoveryRequired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "managed-node durability recovery is unresolved; refusing Stop/update boundary: {}. Start the exact receipt-bound node and complete one authenticated clean shutdown before updating",
            self.reason
        )
    }
}

impl std::error::Error for ManagedDurabilityRecoveryRequired {}

pub fn is_managed_durability_recovery_required(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.is::<ManagedDurabilityRecoveryRequired>())
}

pub const UPDATE_HOLDS_NODE: &str = "ARC couldn't finish an update. Quit ARC and open it again.";

#[cfg(unix)]
const NODE_NICE: libc::c_int = 10;

#[cfg(windows)]
fn node_creation_flags() -> u32 {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
    CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | BELOW_NORMAL_PRIORITY_CLASS
}

#[cfg(unix)]
fn set_child_nice(cmd: &mut Command, nice: libc::c_int) {
    unsafe {
        cmd.pre_exec(move || {
            libc::setpriority(libc::PRIO_PROCESS as _, 0, nice);
            Ok(())
        });
    }
}

#[cfg(unix)]
fn process_nice(pid: u32) -> libc::c_int {
    unsafe { libc::getpriority(libc::PRIO_PROCESS as _, pid as libc::id_t) }
}

#[cfg(unix)]
fn low_priority_warning(nice: libc::c_int) -> Option<String> {
    (nice < NODE_NICE).then(|| {
        format!(
            "could not start arc-node at low priority (nice value {}, wanted {}); it runs at the priority ARC itself has, and jobs still run",
            nice, NODE_NICE
        )
    })
}

#[cfg(unix)]
fn unlowered_priority_warning(pid: u32) -> Option<String> {
    low_priority_warning(process_nice(pid))
}

#[cfg(unix)]
fn report_unlowered_priority(logs: &Arc<Mutex<VecDeque<LogEntry>>>, pid: Option<u32>) {
    let Some(message) = pid.and_then(unlowered_priority_warning) else {
        return;
    };
    let logs = logs.clone();
    tokio::spawn(async move {
        push_log(&logs, "warn", message).await;
    });
}

fn scrub_managed_node_env(cmd: &mut Command) {
    for &var in INHERITED_UNMANAGED_NODE_ENV_VARS {
        cmd.env_remove(var);
    }
}

fn configure_node_process(cmd: &mut Command) {
    scrub_managed_node_env(cmd);
    #[cfg(windows)]
    {
        cmd.creation_flags(node_creation_flags());
    }
    #[cfg(unix)]
    {
        set_child_nice(cmd, NODE_NICE);
    }
}

pub struct NodeManager {
    child: Option<Child>,
    active_recovery_launch: bool,
    started_at: Option<Instant>,
    pub rpc_port: u16,
    pub logs: Arc<Mutex<VecDeque<LogEntry>>>,
    pub crash_info: Arc<Mutex<Option<CrashInfo>>>,
    stopping: Arc<std::sync::atomic::AtomicBool>,
    shutdown_control: Option<DesktopShutdownControl>,
    lifecycle_lock: Option<ManagedLifecycleLock>,
    update_lifecycle_lock: Option<ManagedLifecycleLock>,
    active_launch_plan: Option<ManagedLaunchPlan>,
    update_restart_plan: Option<ManagedLaunchPlan>,
    update_handoff_started: bool,
    update_fenced: bool,
    auto_quiescence: Option<arc_crypto::secret_file::DesktopWorkerQuiescenceRequest>,
    managed_data_dir: Option<PathBuf>,
    durability_failure: Option<String>,
    legacy_windows_stop_context: Option<LegacyWindowsStopContext>,
    legacy_windows_stop_error: Option<String>,
    pub active_worker_threads: Option<u32>,
    pub active_model_unavailable: Option<ModelUnavailableReason>,
    desired_running: bool,
    crash_restart_policy: CrashRestartPolicy,
    update_restart_was_desired: bool,
    update_suspended_crash_retry: Option<SuspendedCrashRetry>,
    #[cfg(test)]
    test_ram_gb: Option<u64>,
    #[cfg(test)]
    test_spawn_outcomes: VecDeque<Result<(), std::io::ErrorKind>>,
    #[cfg(test)]
    test_binary_override: Option<PathBuf>,
}

#[derive(Debug)]
enum RecoverablePreSpawnError {
    PortsBusy(String),
    ProcessSpawn(String),
}

impl std::fmt::Display for RecoverablePreSpawnError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PortsBusy(message) | Self::ProcessSpawn(message) => formatter.write_str(message),
        }
    }
}

#[derive(Debug)]
enum ManagedLaunchError {
    Recoverable(RecoverablePreSpawnError),
    Fatal(anyhow::Error),
}

impl ManagedLaunchError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Recoverable(error) => anyhow::anyhow!("{error}"),
            Self::Fatal(error) => error,
        }
    }
}

impl From<anyhow::Error> for ManagedLaunchError {
    fn from(error: anyhow::Error) -> Self {
        Self::Fatal(error)
    }
}

impl From<std::io::Error> for ManagedLaunchError {
    fn from(error: std::io::Error) -> Self {
        Self::Fatal(error.into())
    }
}

#[cfg(any(windows, test))]
fn is_transient_windows_spawn_raw_os_error(code: i32) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    matches!(code, ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
}

fn is_transient_process_spawn_error(error: &std::io::Error) -> bool {
    if matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::OutOfMemory
            | std::io::ErrorKind::ResourceBusy
            | std::io::ErrorKind::ExecutableFileBusy
    ) {
        return true;
    }
    #[cfg(windows)]
    if error
        .raw_os_error()
        .is_some_and(is_transient_windows_spawn_raw_os_error)
    {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error().is_some_and(|code| {
        matches!(
            code,
            libc::EAGAIN | libc::EINTR | libc::ENOMEM | libc::EBUSY | libc::ETXTBSY
        )
    }) {
        return true;
    }
    false
}

struct ManagedStopFlag(Arc<std::sync::atomic::AtomicBool>);

impl ManagedStopFlag {
    fn new(flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        Self(flag)
    }
}

impl Drop for ManagedStopFlag {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

struct SuspendedCrashRetry {
    plan: Option<ManagedLaunchPlan>,
    policy: CrashRestartPolicy,
}

#[derive(Clone, Debug, Default)]
struct CrashRestartPolicy {
    restarts_attempted: u8,
    slow_restarts_attempted: u8,
    auto_start_enabled: bool,
    retry_at: Option<Instant>,
}

impl CrashRestartPolicy {
    fn reset(&mut self) {
        *self = Self {
            auto_start_enabled: self.auto_start_enabled,
            ..Self::default()
        };
    }

    fn slow_retry_pending(&self) -> bool {
        self.slow_restarts_attempted > 0 && self.retry_at.is_some()
    }

    fn schedule_after_crash(&mut self, now: Instant) -> Option<(u8, Duration)> {
        if self.restarts_attempted >= MAX_CRASH_RESTARTS {
            if !self.auto_start_enabled {
                self.retry_at = None;
                return None;
            }
            let delay = Duration::from_secs(10 * 60)
                .saturating_mul(1u32 << self.slow_restarts_attempted.min(3))
                .min(Duration::from_secs(60 * 60));
            self.slow_restarts_attempted = self.slow_restarts_attempted.saturating_add(1);
            self.retry_at = Some(now + delay);
            return Some((self.restarts_attempted, delay));
        }
        let exponent = self.restarts_attempted as u32;
        let delay = CRASH_RESTART_BASE_DELAY
            .saturating_mul(1u32 << exponent)
            .min(CRASH_RESTART_MAX_DELAY);
        self.restarts_attempted += 1;
        self.retry_at = Some(now + delay);
        Some((self.restarts_attempted, delay))
    }

    fn is_due(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|retry_at| retry_at <= now)
    }

    fn consume_due(&mut self, now: Instant) -> bool {
        if self.is_due(now) {
            self.retry_at = None;
            true
        } else {
            false
        }
    }

    fn reset_after_stable_run(&mut self, now: Instant, started_at: Instant) -> bool {
        if now.saturating_duration_since(started_at) >= CRASH_RESTART_STABLE_RUNTIME {
            self.reset();
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CrashInfo {
    pub exit_code: Option<i32>,
    pub message: String,
    pub at_millis: i64,
}

#[derive(Clone, Debug, Default)]
pub struct TestnetResources {
    pub seeds_file: Option<PathBuf>,
    pub genesis_file: Option<PathBuf>,
}

fn read_bounded_bundle_resource(path: &Path, name: &str) -> anyhow::Result<Vec<u8>> {
    require_regular_bundle_resource(path, name)?;
    let mut file = std::fs::File::open(path)
        .with_context(|| format!("cannot open signed bundle resource {name}"))?;
    let length = file.metadata()?.len();
    anyhow::ensure!(
        length > 0 && length <= DESKTOP_NETWORK_RESOURCE_MAX_BYTES,
        "signed bundle resource {name} has invalid bounded size {length}"
    );
    let mut bytes = Vec::with_capacity(length as usize);
    std::io::Read::by_ref(&mut file)
        .take(DESKTOP_NETWORK_RESOURCE_MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= DESKTOP_NETWORK_RESOURCE_MAX_BYTES,
        "signed bundle resource {name} exceeded its bounded size while reading"
    );
    Ok(bytes)
}

fn stable_network_replacement_staging(path: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(".");
    name.push(
        path.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("network-resource")),
    );
    name.push(".arc-stable-network.replace");
    path.with_file_name(name)
}

fn durably_replace_stable_network_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if contents.is_empty() || contents.len() as u64 > DESKTOP_NETWORK_RESOURCE_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "stable network resource has an invalid bounded size",
        ));
    }
    let staging = stable_network_replacement_staging(path);
    let mut file = match arc_crypto::secret_file::open_private_read_write(&staging) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            arc_crypto::secret_file::create_new_private(&staging)?
        }
        Err(error) => return Err(error),
    };
    file.set_len(0)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);

    #[cfg(windows)]
    arc_crypto::secret_file::windows_move_path_write_through(&staging, path, true)?;
    #[cfg(unix)]
    {
        std::fs::rename(&staging, path)?;
        arc_crypto::secret_file::sync_parent_directory(path)?;
    }
    #[cfg(not(any(unix, windows)))]
    std::fs::rename(&staging, path)?;

    drop(arc_crypto::secret_file::open_private(path)?);
    Ok(())
}

fn materialize_stable_testnet_resources(
    data_dir: &Path,
    bundle: &TestnetResources,
    lifecycle_lock: &ManagedLifecycleLock,
) -> anyhow::Result<TestnetResources> {
    let data_dir = data_dir.canonicalize().with_context(|| {
        format!(
            "cannot canonicalize managed data directory before network identity materialization: {}",
            data_dir.display()
        )
    })?;
    lifecycle_lock.ensure_data_dir(&data_dir)?;
    let lifecycle = arc_crypto::secret_file::desktop_shutdown_lifecycle_state(&data_dir)
        .context("cannot inspect managed-node lifecycle before network identity materialization")?;
    let network_dir = data_dir.join(DESKTOP_NETWORK_IDENTITY_DIR_NAME);
    let network_namespace_lock =
        arc_crypto::secret_file::acquire_private_directory_namespace_lock(&network_dir)
            .with_context(|| {
                format!(
                    "cannot lock stable network identity namespace {}",
                    network_dir.display()
                )
            })?;
    network_namespace_lock
        .restore_interrupted()
        .with_context(|| {
            format!(
                "cannot restore interrupted stable network identity namespace {}",
                network_dir.display()
            )
        })?;
    let network_dir = network_namespace_lock.target().to_path_buf();
    let stable_seeds = network_dir.join(DESKTOP_STABLE_SEEDS_FILE_NAME);
    let stable_genesis = network_dir.join(DESKTOP_STABLE_GENESIS_FILE_NAME);

    if lifecycle.is_clear() {
        let (bundle_seeds, bundle_genesis) = required_testnet_resources(bundle)?;
        let seeds = read_bounded_bundle_resource(bundle_seeds, DESKTOP_STABLE_SEEDS_FILE_NAME)?;
        let genesis =
            read_bounded_bundle_resource(bundle_genesis, DESKTOP_STABLE_GENESIS_FILE_NAME)?;
        arc_crypto::secret_file::secure_private_directory_tree(&network_dir).with_context(
            || {
                format!(
                    "cannot durably create stable network identity directory {}",
                    network_dir.display()
                )
            },
        )?;
        durably_replace_stable_network_file(&stable_seeds, &seeds)
            .context("cannot durably materialize stable signed seed identity")?;
        durably_replace_stable_network_file(&stable_genesis, &genesis)
            .context("cannot durably materialize stable signed genesis identity")?;
        network_namespace_lock
            .rebarrier_existing()
            .with_context(|| {
                format!(
                    "cannot rebarrier stable network identity namespace {}",
                    network_dir.display()
                )
            })?;
    } else {
        arc_crypto::secret_file::validate_private_directory(&network_dir).with_context(|| {
            format!(
                "managed-node recovery fence exists but stable network directory {} is unavailable",
                network_dir.display()
            )
        })?;
        for (path, name) in [
            (&stable_seeds, DESKTOP_STABLE_SEEDS_FILE_NAME),
            (&stable_genesis, DESKTOP_STABLE_GENESIS_FILE_NAME),
        ] {
            let file = arc_crypto::secret_file::open_private(path).with_context(|| {
                format!("managed-node recovery fence exists but stable {name} is unavailable")
            })?;
            let length = file.metadata()?.len();
            anyhow::ensure!(
                length > 0 && length <= DESKTOP_NETWORK_RESOURCE_MAX_BYTES,
                "stable recovery resource {name} has invalid bounded size {length}"
            );
        }
    }

    Ok(TestnetResources {
        seeds_file: Some(stable_seeds.canonicalize()?),
        genesis_file: Some(stable_genesis.canonicalize()?),
    })
}

fn build_legacy_windows_stop_context(
    config: &NodeConfig,
    data_dir: PathBuf,
    validator_seed: Zeroizing<String>,
    resources: &TestnetResources,
) -> anyhow::Result<LegacyWindowsStopContext> {
    let (seeds_file, genesis_file) = required_testnet_resources(resources)?;
    anyhow::ensure!(
        !validator_seed.is_empty() && validator_seed.len() <= LEGACY_VALIDATOR_SEED_MAX_BYTES,
        "persisted legacy validator identity has an invalid bounded length"
    );
    anyhow::ensure!(
        std::fs::symlink_metadata(&data_dir).is_ok_and(
            |metadata| metadata.file_type().is_dir() && !metadata.file_type().is_symlink()
        ),
        "preserved legacy node data directory is not a regular non-link directory"
    );
    Ok(LegacyWindowsStopContext {
        data_dir,
        validator_seed,
        seeds_file: seeds_file.canonicalize()?,
        genesis_file: genesis_file.canonicalize()?,
        allowed_port_pairs: (0..5)
            .map(|offset| {
                (
                    config.rpc_port.saturating_add(offset * 10),
                    config.p2p_port.saturating_add(offset * 10),
                )
            })
            .collect(),
        model_path: config.model_path.as_deref().map(PathBuf::from),
        worker_mode: config.role == "worker" && config.model_path.is_some(),
    })
}

impl NodeManager {
    pub fn new() -> Self {
        Self {
            child: None,
            active_recovery_launch: false,
            started_at: None,
            rpc_port: 9090,
            logs: Arc::new(Mutex::new(VecDeque::with_capacity(LOG_RING_SIZE))),
            crash_info: Arc::new(Mutex::new(None)),
            stopping: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            shutdown_control: None,
            lifecycle_lock: None,
            update_lifecycle_lock: None,
            active_launch_plan: None,
            update_restart_plan: None,
            update_handoff_started: false,
            update_fenced: false,
            auto_quiescence: None,
            managed_data_dir: None,
            durability_failure: None,
            legacy_windows_stop_context: None,
            legacy_windows_stop_error: None,
            active_worker_threads: None,
            active_model_unavailable: None,
            desired_running: false,
            crash_restart_policy: CrashRestartPolicy::default(),
            update_restart_was_desired: false,
            update_suspended_crash_retry: None,
            #[cfg(test)]
            test_ram_gb: None,
            #[cfg(test)]
            test_spawn_outcomes: VecDeque::new(),
            #[cfg(test)]
            test_binary_override: None,
        }
    }

    pub fn configure_rpc_port_if_stopped(&mut self, rpc_port: u16) -> bool {
        if self.is_running() {
            return false;
        }
        self.rpc_port = rpc_port;
        true
    }

    pub async fn clear_crash(&self) {
        *self.crash_info.lock().await = None;
    }

    pub fn clear_desired_running(&mut self) {
        self.desired_running = false;
        self.crash_restart_policy.retry_at = None;
    }

    pub fn set_crash_autostart_enabled(&mut self, enabled: bool) {
        self.crash_restart_policy.auto_start_enabled = enabled;
        if !enabled {
            self.cancel_slow_crash_retry();
        }
    }

    pub fn cancel_slow_crash_retry(&mut self) {
        if self.child.is_none() && self.crash_restart_policy.slow_retry_pending() {
            self.clear_desired_running();
            self.lifecycle_lock = None;
            self.active_launch_plan = None;
        }
    }

    pub fn slow_crash_wait_pending(&self) -> bool {
        self.child.is_none()
            && self.desired_running
            && self.crash_restart_policy.slow_retry_pending()
    }

    fn suspend_slow_crash_retry_for_update(&mut self) -> bool {
        if !self.slow_crash_wait_pending() {
            return false;
        }
        self.update_suspended_crash_retry = Some(SuspendedCrashRetry {
            plan: self.active_launch_plan.take(),
            policy: self.crash_restart_policy.clone(),
        });
        self.clear_desired_running();
        true
    }

    async fn restore_suspended_crash_retry(&mut self) {
        let Some(suspended) = self.update_suspended_crash_retry.take() else {
            return;
        };
        let auto_start_enabled = self.crash_restart_policy.auto_start_enabled;
        self.crash_restart_policy = suspended.policy;
        self.crash_restart_policy.auto_start_enabled = auto_start_enabled;
        self.active_launch_plan = suspended.plan;
        self.desired_running = true;
        if self.lifecycle_lock.is_none() || self.active_launch_plan.is_none() {
            self.fail_crash_restart(
                "the update boundary could not return the exact launch and its lifecycle lease",
            )
            .await;
            return;
        }
        if !auto_start_enabled {
            self.cancel_slow_crash_retry();
        }
    }

    pub fn crash_retry_in_secs(&self) -> Option<u64> {
        (self.desired_running && self.crash_restart_policy.slow_retry_pending()).then(|| {
            self.crash_restart_policy
                .retry_at
                .unwrap()
                .saturating_duration_since(Instant::now())
                .as_secs()
        })
    }

    pub async fn supervise_managed_node(&mut self) {
        self.try_reap_if_crashed().await;
        if self.child.is_some() {
            if let Some(started_at) = self.started_at {
                self.crash_restart_policy
                    .reset_after_stable_run(Instant::now(), started_at);
            }
        }
        self.try_restart_after_crash().await;
    }

    async fn try_restart_after_crash(&mut self) {
        if !self.desired_running
            || self.child.is_some()
            || self.update_lifecycle_lock.is_some()
            || self.update_handoff_started
            || !self.crash_restart_policy.is_due(Instant::now())
        {
            return;
        }
        let Some(plan) = self.active_launch_plan.clone() else {
            self.fail_crash_restart("the exact prior launch plan is unavailable")
                .await;
            return;
        };
        let Some(lifecycle_lock) = self.lifecycle_lock.take() else {
            self.fail_crash_restart("the managed data-directory lifecycle lock is unavailable")
                .await;
            return;
        };
        let resources = TestnetResources {
            seeds_file: Some(plan.seeds.path.clone()),
            genesis_file: Some(plan.genesis.path.clone()),
        };
        push_log(
            &self.logs,
            "warn",
            format!(
                "retrying crashed arc-node with its exact saved launch (attempt {}/{})",
                self.crash_restart_policy.restarts_attempted, MAX_CRASH_RESTARTS
            ),
        )
        .await;
        let recovery_launch = self
            .managed_data_dir
            .as_deref()
            .and_then(|dir| arc_crypto::secret_file::desktop_shutdown_lifecycle_state(dir).ok())
            .is_some_and(|state| !state.is_clear());
        let result = self
            .start_while_lifecycle_locked(
                &plan.config,
                &plan.validator_keyfile.path,
                &resources,
                &lifecycle_lock,
                Some(&plan),
                recovery_launch,
            )
            .await;
        match result {
            Ok(()) => {
                self.lifecycle_lock = Some(lifecycle_lock);
                if recovery_launch {
                    self.desired_running = true;
                    let stop = self.stop_and_retain_lifecycle_lock().await;
                    match stop {
                        Ok(outcome) => {
                            let Some(recovery_lock) = outcome.lifecycle_lock else {
                                self.fail_crash_restart("the recovered lifecycle lock was lost")
                                    .await;
                                return;
                            };
                            let recovery_clear = self
                                .managed_data_dir
                                .as_deref()
                                .and_then(|dir| {
                                    arc_crypto::secret_file::desktop_shutdown_lifecycle_state(dir)
                                        .ok()
                                })
                                .is_some_and(|state| state.is_clear());
                            if !recovery_clear {
                                self.lifecycle_lock = Some(recovery_lock);
                                self.fail_crash_restart(
                                    "the authenticated recovery boundary remains unresolved",
                                )
                                .await;
                                return;
                            }
                            let resources = TestnetResources {
                                seeds_file: Some(plan.seeds.path.clone()),
                                genesis_file: Some(plan.genesis.path.clone()),
                            };
                            match self
                                .start_while_lifecycle_locked(
                                    &plan.config,
                                    &plan.validator_keyfile.path,
                                    &resources,
                                    &recovery_lock,
                                    Some(&plan),
                                    false,
                                )
                                .await
                            {
                                Ok(()) => {
                                    self.lifecycle_lock = Some(recovery_lock);
                                    self.desired_running = true;
                                }
                                Err(ManagedLaunchError::Recoverable(error)) => {
                                    self.handle_recoverable_crash_restart_failure(
                                        plan,
                                        recovery_lock,
                                        error,
                                    )
                                    .await;
                                    return;
                                }
                                Err(ManagedLaunchError::Fatal(error)) => {
                                    self.lifecycle_lock = Some(recovery_lock);
                                    self.fail_crash_restart(&error.to_string()).await;
                                    return;
                                }
                            }
                        }
                        Err(error) => {
                            self.fail_crash_restart(&error.to_string()).await;
                            return;
                        }
                    }
                }
                self.crash_restart_policy.consume_due(Instant::now());
                self.note_successful_spawn().await;
            }
            Err(ManagedLaunchError::Recoverable(error)) => {
                self.handle_recoverable_crash_restart_failure(plan, lifecycle_lock, error)
                    .await;
            }
            Err(ManagedLaunchError::Fatal(error)) => {
                drop(lifecycle_lock);
                self.fail_crash_restart(&error.to_string()).await;
            }
        }
    }

    async fn handle_recoverable_crash_restart_failure(
        &mut self,
        plan: ManagedLaunchPlan,
        lifecycle_lock: ManagedLifecycleLock,
        error: RecoverablePreSpawnError,
    ) {
        if self.child.is_some() {
            self.lifecycle_lock = Some(lifecycle_lock);
            self.fail_crash_restart(&format!(
                "managed child is unexpectedly present after pre-spawn failure: {error}"
            ))
            .await;
            return;
        }
        let Some(data_dir) = self.managed_data_dir.as_deref() else {
            drop(lifecycle_lock);
            self.fail_crash_restart(&format!(
                "managed node data directory is unavailable after pre-spawn failure: {error}"
            ))
            .await;
            return;
        };
        if let Err(lock_error) = lifecycle_lock.ensure_data_dir(data_dir) {
            drop(lifecycle_lock);
            self.fail_crash_restart(&format!(
                "managed lifecycle lease is no longer valid after pre-spawn failure ({error}): {lock_error}"
            ))
            .await;
            return;
        }
        if let Err(receipt_error) = self.refresh_durability_failure() {
            drop(lifecycle_lock);
            self.fail_crash_restart(&format!(
                "managed shutdown receipt inspection failed after pre-spawn failure ({error}): {receipt_error}"
            ))
            .await;
            return;
        }
        let message = error.to_string();
        let Some((attempt, delay)) = self
            .crash_restart_policy
            .schedule_after_crash(Instant::now())
        else {
            drop(lifecycle_lock);
            self.fail_crash_restart(&format!(
                "recoverable pre-spawn failure exhausted {MAX_CRASH_RESTARTS} automatic restarts: {message}"
            ))
            .await;
            return;
        };
        self.lifecycle_lock = Some(lifecycle_lock);
        self.active_launch_plan = Some(plan);
        self.desired_running = true;
        *self.crash_info.lock().await = Some(CrashInfo {
            exit_code: None,
            message: message.clone(),
            at_millis: chrono::Utc::now().timestamp_millis(),
        });
        push_log(
            &self.logs,
            "warn",
            format!(
                "recoverable arc-node pre-spawn failure ({message}); crash retry (fast attempts {attempt}/{MAX_CRASH_RESTARTS}) scheduled in {}s",
                delay.as_secs()
            ),
        )
        .await;
    }

    async fn fail_crash_restart(&mut self, reason: &str) {
        self.desired_running = false;
        self.crash_restart_policy.retry_at = None;
        if self.child.is_none() {
            self.lifecycle_lock = None;
            self.active_launch_plan = None;
        }
        let message = format!("automatic crash recovery stopped: {reason}");
        *self.crash_info.lock().await = Some(CrashInfo {
            exit_code: None,
            message: message.clone(),
            at_millis: chrono::Utc::now().timestamp_millis(),
        });
        push_log(&self.logs, "error", message).await;
    }

    pub fn configure_legacy_windows_stop_context(
        &mut self,
        config: &NodeConfig,
        migration_notice: &DataMigrationNotice,
        validator_seed: Zeroizing<String>,
        resources: &TestnetResources,
    ) -> anyhow::Result<()> {
        let result = (|| {
            let active_data_dir = resolve_data_dir(&config.data_dir)
                .canonicalize()
                .with_context(|| {
                    format!(
                        "cannot canonicalize configured active node data directory {}",
                        resolve_data_dir(&config.data_dir).display()
                    )
                })?;
            let notice_active_data_dir = resolve_data_dir(&migration_notice.active_data_dir)
                .canonicalize()
                .context("cannot canonicalize migration notice active data directory")?;
            anyhow::ensure!(
                active_data_dir == notice_active_data_dir,
                "migration notice active directory does not match the persisted node config"
            );
            let data_dir = resolve_data_dir(&migration_notice.legacy_data_dir)
                .canonicalize()
                .context("cannot canonicalize preserved legacy node data directory")?;
            build_legacy_windows_stop_context(config, data_dir, validator_seed, resources)
        })();
        match result {
            Ok(context) => {
                self.legacy_windows_stop_context = Some(context);
                self.legacy_windows_stop_error = None;
                Ok(())
            }
            Err(error) => {
                self.legacy_windows_stop_context = None;
                self.legacy_windows_stop_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    pub fn block_legacy_windows_reconciliation(&mut self, reason: impl Into<String>) {
        self.legacy_windows_stop_context = None;
        self.legacy_windows_stop_error = Some(reason.into());
    }

    pub fn configure_managed_data_dir(&mut self, configured: &str) -> anyhow::Result<()> {
        let data_dir = resolve_data_dir(configured);
        if !data_dir.exists() {
            self.durability_failure = None;
            self.managed_data_dir = Some(data_dir);
            return Ok(());
        }
        let data_dir = data_dir.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize configured managed node data directory {}",
                data_dir.display()
            )
        })?;
        self.managed_data_dir = Some(data_dir.clone());
        match arc_crypto::secret_file::desktop_shutdown_lifecycle_state(&data_dir) {
            Ok(state) if !state.is_clear() => {
                self.durability_failure = Some(
                    "a prior managed node shutdown did not durably acknowledge its final WAL barrier"
                        .into(),
                );
            }
            Ok(_) => self.durability_failure = None,
            Err(error) => {
                let reason = format!(
                    "the private managed-node shutdown receipt cannot be validated: {error}"
                );
                self.durability_failure = Some(reason.clone());
                anyhow::bail!(reason);
            }
        }
        Ok(())
    }

    fn refresh_durability_failure(&mut self) -> anyhow::Result<()> {
        let Some(data_dir) = self.managed_data_dir.as_deref() else {
            return Ok(());
        };
        match arc_crypto::secret_file::desktop_shutdown_lifecycle_state(data_dir) {
            Ok(state) if !state.is_clear() => {
                self.durability_failure = Some(
                    "the managed node has not acknowledged a successful final WAL durability barrier"
                        .into(),
                );
                Ok(())
            }
            Ok(_) => {
                self.durability_failure = None;
                Ok(())
            }
            Err(error) => {
                let reason = format!(
                    "the private managed-node shutdown receipt cannot be validated: {error}"
                );
                self.durability_failure = Some(reason.clone());
                anyhow::bail!(reason)
            }
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(|c| c.id())
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0)
    }

    pub fn require_idle_for_binary_check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.lifecycle_lock.is_none() && self.child.is_none() && !self.desired_running,
            "ARC is running or recovering your node. Stop the node before running setup again."
        );
        Ok(())
    }

    pub fn require_no_pending_crash_recovery(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.desired_running || self.child.is_some(),
            "ARC is recovering your node after it stopped unexpectedly. Wait for recovery, or stop the node before starting again."
        );
        Ok(())
    }

    pub fn is_running(&mut self) -> bool {
        self.child.is_some()
    }

    pub(crate) fn requires_completed_stop_before_start(&self) -> bool {
        (self.child.is_some() && self.active_recovery_launch)
            || (!self.desired_running && (self.child.is_some() || self.lifecycle_lock.is_some()))
    }

    pub(crate) fn running_as_observer(&self) -> bool {
        self.child.is_some()
            && (self.active_recovery_launch
                || self.active_launch_plan.as_ref().is_some_and(|plan| {
                    matches!(plan.compute_mode, ManagedComputeLaunchMode::Observer)
                }))
    }

    pub(crate) fn has_pending_or_running_compute(&self) -> bool {
        (self.child.is_some() || self.desired_running)
            && self.active_launch_plan.as_ref().is_some_and(|plan| {
                !matches!(plan.compute_mode, ManagedComputeLaunchMode::Observer)
            })
    }

    pub(crate) fn is_idle_for_startup_retry(&self) -> bool {
        self.child.is_none()
            && !self.desired_running
            && self.lifecycle_lock.is_none()
            && self.update_lifecycle_lock.is_none()
            && !self.update_handoff_started
            && !self.update_fenced
            && self.update_restart_plan.is_none()
            && !self.update_restart_was_desired
            && self.update_suspended_crash_retry.is_none()
            && self.auto_quiescence.is_none()
            && !self.active_recovery_launch
            && !self.stopping.load(std::sync::atomic::Ordering::SeqCst)
            && self.legacy_windows_stop_context.is_none()
            && self.crash_restart_policy.retry_at.is_none()
    }

    pub async fn start(
        &mut self,
        config: &NodeConfig,
        validator_keyfile: &Path,
        resources: &TestnetResources,
        lifecycle_lock: ManagedLifecycleLock,
    ) -> anyhow::Result<()> {
        self.start_while_lifecycle_locked(
            config,
            validator_keyfile,
            resources,
            &lifecycle_lock,
            None,
            false,
        )
        .await
        .map_err(ManagedLaunchError::into_anyhow)?;
        self.lifecycle_lock = Some(lifecycle_lock);
        self.desired_running = true;
        self.crash_restart_policy.reset();
        self.note_successful_spawn().await;
        Ok(())
    }

    #[cfg(not(test))]
    fn spawn_node_command(&mut self, cmd: &mut Command) -> std::io::Result<Child> {
        cmd.spawn()
    }

    #[cfg(test)]
    fn spawn_node_command(&mut self, cmd: &mut Command) -> std::io::Result<Child> {
        if let Some(Err(kind)) = self.test_spawn_outcomes.pop_front() {
            return Err(std::io::Error::new(kind, "simulated process spawn failure"));
        }
        cmd.spawn()
    }

    async fn note_successful_spawn(&self) {
        *self.crash_info.lock().await = None;
        push_log(
            &self.logs,
            "info",
            format!("arc-node started on 127.0.0.1:{}", self.rpc_port),
        )
        .await;
    }

    async fn start_while_lifecycle_locked(
        &mut self,
        config: &NodeConfig,
        validator_keyfile: &Path,
        resources: &TestnetResources,
        lifecycle_lock: &ManagedLifecycleLock,
        resume_plan: Option<&ManagedLaunchPlan>,
        recovery_retry: bool,
    ) -> Result<(), ManagedLaunchError> {
        if self.update_lifecycle_lock.is_some() {
            return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                "a signed desktop update is installing; refusing to start arc-node until this GUI relaunches"
            )));
        }
        if self.is_running() {
            return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                "managed arc-node is already running"
            )));
        }

        let config_with_dropped_model;
        let config = match resume_plan.and_then(|plan| plan.dropped_model.as_deref()) {
            Some(model) if config.model_path.is_none() => {
                config_with_dropped_model = NodeConfig {
                    model_path: Some(model.to_owned()),
                    ..config.clone()
                };
                &config_with_dropped_model
            }
            _ => config,
        };

        #[cfg(not(test))]
        let mut effective = effective_launch_config(config);
        #[cfg(test)]
        let mut effective = match self.test_ram_gb {
            Some(ram_gb) => effective_launch_config_for_ram(config, ram_gb),
            None => effective_launch_config(config),
        };
        let (detected_visible_ram_bytes, logical_cores) =
            crate::hardware::visible_ram_bytes_and_cores();
        #[cfg(not(test))]
        let visible_ram_bytes = detected_visible_ram_bytes;
        #[cfg(test)]
        let visible_ram_bytes = self
            .test_ram_gb
            .map(|ram_gb| ram_gb.saturating_mul(crate::hardware::GIB))
            .unwrap_or(detected_visible_ram_bytes);
        if matches!(effective, std::borrow::Cow::Owned(_)) {
            push_log(
                &self.logs,
                "warn",
                "compute contribution is off or this computer is below the model RAM minimum; starting as an observer without the model or worker flags. Saved settings are unchanged."
                    .to_string(),
            )
            .await;
        }
        let configured_model = effective.model_path.clone();
        let model_preflight = drop_unavailable_model(&mut effective);
        let dropped_model = model_preflight.as_ref().and(configured_model);
        if let Some(preflight) = model_preflight.as_ref() {
            push_log(&self.logs, "warn", preflight.log_message()).await;
        }
        let config: &NodeConfig = &effective;

        let data_dir = resolve_data_dir(&config.data_dir);
        arc_crypto::secret_file::secure_private_directory_tree(&data_dir).map_err(|error| {
            anyhow::anyhow!(
                "cannot durably secure desktop node data directory {}: {error}",
                data_dir.display()
            )
        })?;
        let data_dir = data_dir.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize desktop node data directory {}",
                data_dir.display()
            )
        })?;
        lifecycle_lock.ensure_data_dir(&data_dir)?;
        self.managed_data_dir = Some(data_dir.clone());
        self.refresh_durability_failure()?;
        let recovery_launch = !arc_crypto::secret_file::desktop_shutdown_lifecycle_state(&data_dir)
            .context("cannot inspect managed-node lifecycle before executable selection")?
            .is_clear();
        let verified_resume = resume_plan
            .map(|plan| plan.verify(lifecycle_lock))
            .transpose()?;
        let binary = if let Some((_, binary, _)) = verified_resume.as_ref() {
            if recovery_launch && !recovery_retry {
                return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                    "cannot resume the pre-update node while its durable shutdown receipt is unresolved"
                )));
            }
            persist_managed_executable_identity(&data_dir, binary)?
        } else if recovery_launch {
            load_managed_executable_identity(&data_dir)?
        } else {
            #[cfg(not(test))]
            let resolved = resolve_binary()?;
            #[cfg(test)]
            let resolved = match self.test_binary_override.as_ref() {
                Some(path) => path.clone(),
                None => resolve_binary()?,
            };
            persist_managed_executable_identity(&data_dir, &resolved)?
        };
        let probe_binary = binary.clone();
        let help_tokens =
            tokio::task::spawn_blocking(move || probe_binary_help_tokens(&probe_binary))
                .await
                .map_err(|error| {
                    ManagedLaunchError::Fatal(anyhow::anyhow!(
                        "arc-node capability probe task failed for {}: {error}",
                        binary.display()
                    ))
                })?
                .map_err(|error| ManagedLaunchError::Fatal(anyhow::Error::new(error)))?;
        if !help_tokens.contains("--validator-key-file") {
            return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                "arc-node at {} cannot load the persistent desktop identity; update the managed node before restarting so the wallet/node address is preserved",
                binary.display()
            )));
        }
        let stable_resources = if let Some((_, _, exact_resources)) = verified_resume.as_ref() {
            exact_resources.clone()
        } else {
            materialize_stable_testnet_resources(&data_dir, resources, lifecycle_lock)?
        };
        let (seeds_file, genesis_file) = required_testnet_resources(&stable_resources)?;
        let validator_keyfile = if let Some((exact_validator_keyfile, _, _)) = verified_resume {
            if exact_validator_keyfile != validator_keyfile.canonicalize()? {
                return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                    "pre-update validator identity path does not match the running node"
                )));
            }
            exact_validator_keyfile
        } else {
            validator_keyfile.to_path_buf()
        };
        let supports_desktop_shutdown = help_tokens.contains("--desktop-shutdown-token-file");
        if !supports_desktop_shutdown {
            return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                "arc-node at {} lacks the authenticated durable desktop shutdown protocol; update the managed node before starting so Stop, Update, and rollback can prove its final WAL barrier",
                binary.display()
            )));
        }
        if !help_tokens.contains("--desktop-lifecycle-nonce") {
            return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                "arc-node at {} lacks the session-bound desktop namespace handoff; update the managed node before starting so Windows cannot bypass the data-directory durability barrier",
                binary.display()
            )));
        }
        let mut shutdown_control = if supports_desktop_shutdown {
            let mut control = prepare_desktop_shutdown_control(&data_dir)?;
            control.bind_receipt_identity(&binary, genesis_file)?;
            if control.receipt_nonce.is_some() {
                self.durability_failure = Some(
                    "a prior managed node shutdown did not durably acknowledge its final WAL barrier"
                        .into(),
                );
            }
            if recovery_retry && control.receipt_nonce.is_none() {
                return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(
                    "automatic recovery launch requires the exact unresolved shutdown receipt"
                )));
            }
            Some(control)
        } else {
            None
        };

        let launch_mode = resolve_managed_compute_launch_mode(
            config,
            visible_ram_bytes,
            recovery_launch,
            resume_plan.and_then(ManagedLaunchPlan::resume_compute_mode),
            PRODUCTION_SHARD_COORDINATOR,
        )?;
        let resolved_launch = resolve_binary_launch_capabilities_with(
            &binary,
            &launch_mode,
            recovery_launch,
            |flag| help_tokens.contains(flag),
        )?;

        let mut launch_plan =
            ManagedLaunchPlan::capture(config, &validator_keyfile, &binary, &stable_resources)?
                .with_compute_mode(launch_mode.clone());
        launch_plan.dropped_model = dropped_model;

        let (rpc_port, p2p_port) = match choose_port_pair(config.rpc_port, config.p2p_port) {
            Ok(pair) => pair,
            Err(error) => {
                self.refresh_durability_failure()?;
                return Err(ManagedLaunchError::Recoverable(
                    RecoverablePreSpawnError::PortsBusy(error.to_string()),
                ));
            }
        };
        if rpc_port != config.rpc_port {
            push_log(
                &self.logs,
                "warn",
                format!(
                    "port {} busy - using {} instead (p2p {} → {})",
                    config.rpc_port, rpc_port, config.p2p_port, p2p_port
                ),
            )
            .await;
        }
        if recovery_launch && config.model_path.is_some() {
            push_log(
                &self.logs,
                "warn",
                "unresolved shutdown durability barrier detected; launching observer-only without a model or worker flags to finish the WAL receipt"
                    .to_string(),
            )
            .await;
        }
        if let Some(warning) = resolved_launch.legacy_recovery_warning(&binary) {
            tracing::warn!("{warning}");
            push_log(&self.logs, "warn", warning).await;
        }

        let mut cmd = Command::new(&binary);
        cmd.arg("--rpc")
            .arg(format!("127.0.0.1:{}", rpc_port))
            .arg("--p2p-port")
            .arg(p2p_port.to_string())
            .arg("--data-dir")
            .arg(&data_dir)
            .arg("--eth-rpc-port")
            .arg("0")
            .arg("--stake")
            .arg("0")
            .arg("--validator-key-file")
            .arg(&validator_keyfile)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(control) = shutdown_control.as_ref() {
            cmd.arg("--desktop-shutdown-token-file")
                .arg(&control.token_file)
                .arg("--desktop-lifecycle-nonce")
                .arg(hex::encode(lifecycle_lock.session_nonce()?));
        }

        let launch_threads = resolve_launch_worker_threads(config, &launch_mode, logical_cores);
        if let Some(n) = launch_threads {
            cmd.env("RAYON_NUM_THREADS", n.to_string());
            if help_tokens.contains("--threads") {
                cmd.arg("--threads").arg(n.to_string());
            } else {
                push_log(
                    &self.logs,
                    "info",
                    format!(
                        "limiting node to {} cores via RAYON_NUM_THREADS (this arc-node has no --threads flag)",
                        n
                    ),
                )
                .await;
            }
        }

        configure_node_process(&mut cmd);

        cmd.arg("--seeds-file")
            .arg(seeds_file)
            .arg("--genesis")
            .arg(genesis_file);

        if keep_awake_during_jobs_for_mode(config, &launch_mode) {
            if help_tokens.contains("--prevent-sleep-during-jobs") {
                cmd.arg("--prevent-sleep-during-jobs");
            } else {
                push_log(
                    &self.logs,
                    "warn",
                    "this arc-node cannot keep the computer awake during jobs; update arc-node to use that setting"
                        .to_string(),
                )
                .await;
            }
        }

        append_compute_launch_args_for_launch(&mut cmd, config, &resolved_launch);

        push_log(
            &self.logs,
            "info",
            format!(
                "spawning {} --rpc 127.0.0.1:{} --p2p-port {} --stake 0 --validator-key-file <app-owned-private-keyfile> {}{}{}",
                binary.display(),
                rpc_port,
                p2p_port,
                match &resolved_launch {
                    ResolvedComputeLaunch::FullIntegerWorker => {
                        "--community-mode --full-integer-worker ".to_string()
                    }
                    ResolvedComputeLaunch::CommunityShardWorker {
                        max_working_set_bytes,
                        ..
                    } => format!(
                        "--community-shard-worker --community-shard-max-working-set-bytes {} ",
                        max_working_set_bytes
                    ),
                    ResolvedComputeLaunch::Observer(_) => String::new(),
                },
                launch_threads
                    .map(|n| format!("({} cores) ", n))
                    .unwrap_or_default(),
                match &resolved_launch {
                    ResolvedComputeLaunch::Observer(isolation) => {
                        isolation.spawn_log_label().to_string()
                    }
                    ResolvedComputeLaunch::FullIntegerWorker
                    | ResolvedComputeLaunch::CommunityShardWorker { .. } => config
                        .model_path
                        .as_deref()
                        .map(|p| format!("--model {}", p))
                        .unwrap_or_else(|| "(observer, no --model)".into()),
                },
            ),
        )
        .await;

        if let Some(control) = shutdown_control.as_mut() {
            control.ensure_receipt_armed()?;
            self.durability_failure = Some(
                "the running managed node has not yet acknowledged its final WAL durability barrier"
                    .into(),
            );
        }
        self.stopping
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let mut child = match self.spawn_node_command(&mut cmd) {
            Ok(child) => child,
            Err(error) => {
                self.refresh_durability_failure()?;
                let message = format!(
                    "Failed to start arc-node at {}: {}. If this is your first launch, the binary should have been auto-downloaded. Check ~/.arc/bin/arc-node exists and is executable.",
                    binary.display(),
                    error
                );
                if is_transient_process_spawn_error(&error) {
                    return Err(ManagedLaunchError::Recoverable(
                        RecoverablePreSpawnError::ProcessSpawn(message),
                    ));
                }
                return Err(ManagedLaunchError::Fatal(anyhow::anyhow!(message)));
            }
        };

        self.rpc_port = rpc_port;
        self.started_at = Some(Instant::now());
        self.shutdown_control = shutdown_control;
        self.active_worker_threads = config.worker_threads.filter(|n| *n > 0);
        self.active_model_unavailable = model_preflight.as_ref().map(|preflight| preflight.reason);
        self.active_launch_plan = Some(launch_plan);

        if let Some(stdout) = child.stdout.take() {
            let logs = self.logs.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    push_log(&logs, "info", line).await;
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let logs = self.logs.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    let level = classify_level(&line);
                    push_log(&logs, level, line).await;
                }
            });
        }

        #[cfg(unix)]
        {
            report_unlowered_priority(&self.logs, child.id());
        }

        self.child = Some(child);
        self.active_recovery_launch = recovery_launch;
        crate::sharing_awake::set_worker(
            if config.role == "worker"
                && config.model_path.is_some()
                && self.active_model_unavailable.is_none()
            {
                self.pid()
            } else {
                None
            },
        );
        Ok(())
    }

    pub async fn try_reap_if_crashed(&mut self) {
        if self.child.is_none() {
            return;
        }
        let Some(child) = self.child.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                let was_stopping = self
                    .stopping
                    .swap(false, std::sync::atomic::Ordering::SeqCst);
                crate::sharing_awake::set_worker(None);
                self.child = None;
                self.active_recovery_launch = false;
                self.started_at = None;
                self.shutdown_control = None;
                self.active_worker_threads = None;
                self.active_model_unavailable = None;
                if !was_stopping {
                    let code = status.code();
                    let message = format!(
                        "arc-node exited unexpectedly{}",
                        code.map(|c| format!(" (code {})", c)).unwrap_or_default()
                    );
                    let was_desired = self.desired_running;
                    let retry_schedule = if was_desired && self.active_launch_plan.is_some() {
                        self.crash_restart_policy
                            .schedule_after_crash(Instant::now())
                    } else {
                        None
                    };
                    let retry_exhausted = was_desired
                        && self.active_launch_plan.is_some()
                        && retry_schedule.is_none();
                    let missing_plan = was_desired && self.active_launch_plan.is_none();
                    if retry_exhausted || missing_plan || !was_desired {
                        self.desired_running = false;
                        self.lifecycle_lock = None;
                        self.active_launch_plan = None;
                    }
                    push_log(&self.logs, "error", message.clone()).await;
                    *self.crash_info.lock().await = Some(CrashInfo {
                        exit_code: code,
                        message,
                        at_millis: chrono::Utc::now().timestamp_millis(),
                    });
                    if let Some((attempt, delay)) = retry_schedule {
                        push_log(
                                &self.logs,
                                "warn",
                                format!(
                                    "arc-node crash retry (fast attempts {attempt}/{MAX_CRASH_RESTARTS}) scheduled in {}s",
                                    delay.as_secs()
                                ),
                            )
                            .await;
                    } else if retry_exhausted {
                        push_log(
                                &self.logs,
                                "error",
                                format!(
                                    "arc-node crash recovery stopped after {MAX_CRASH_RESTARTS} automatic restarts; start it manually to begin a new retry budget"
                                ),
                            )
                            .await;
                    } else if missing_plan {
                        let reason = "automatic crash recovery stopped: the exact prior launch plan is unavailable";
                        self.desired_running = false;
                        self.lifecycle_lock = None;
                        self.active_launch_plan = None;
                        *self.crash_info.lock().await = Some(CrashInfo {
                            exit_code: code,
                            message: reason.into(),
                            at_millis: chrono::Utc::now().timestamp_millis(),
                        });
                        push_log(&self.logs, "error", reason.to_string()).await;
                    }
                } else {
                    self.lifecycle_lock = None;
                    self.active_launch_plan = None;
                }
            }
            Ok(None) => {}
            Err(_) => {}
        }
    }

    async fn stop_owned_child(&mut self) -> anyhow::Result<usize> {
        let mut stopped = 0usize;
        if let Some(child) = self.child.as_mut() {
            let stopping = ManagedStopFlag::new(self.stopping.clone());
            let outcome =
                terminate_owned_child(child, self.shutdown_control.as_mut(), GRACEFUL_STOP_TIMEOUT)
                    .await;
            drop(stopping);
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => {
                    let receipt_error = self.refresh_durability_failure().err();
                    let exited_before_stop = error
                        .downcast_ref::<OwnedNodeExitedBeforeStop>()
                        .map(ToString::to_string);
                    let child = self.child.take().expect("owned child remains during stop");
                    let shutdown_control = self.shutdown_control.take();
                    self.restore_child_after_failed_stop(child, shutdown_control);
                    if let Some(note) = exited_before_stop {
                        push_log(&self.logs, "warn", note).await;
                    }
                    if let Some(receipt_error) = receipt_error {
                        return Err(error.context(format!(
                            "shutdown receipt state is also invalid: {receipt_error}"
                        )));
                    }
                    return Err(error);
                }
            };
            self.child = None;
            self.active_recovery_launch = false;
            self.shutdown_control = None;
            self.started_at = None;
            self.active_worker_threads = None;
            self.active_model_unavailable = None;
            self.active_launch_plan = None;
            if let Some(reason) = outcome.forced_reason {
                push_log(
                    &self.logs,
                    "warn",
                    format!(
                        "arc-node did not complete a graceful shutdown ({}); forced termination was required after the bounded wait",
                        reason
                    ),
                )
                .await;
            }
            stopped += 1;
            self.refresh_durability_failure()?;
            *self.crash_info.lock().await = None;
        }
        Ok(stopped)
    }

    fn restore_child_after_failed_stop(
        &mut self,
        mut child: Child,
        shutdown_control: Option<DesktopShutdownControl>,
    ) {
        match child.try_wait() {
            Ok(Some(_status)) => {
                self.active_recovery_launch = false;
                self.started_at = None;
                self.active_worker_threads = None;
                self.active_model_unavailable = None;
                self.lifecycle_lock = None;
                self.active_launch_plan = None;
            }
            Ok(None) | Err(_) => {
                self.child = Some(child);
                self.shutdown_control = shutdown_control;
            }
        }
    }

    async fn stop_and_retain_lifecycle_lock(&mut self) -> anyhow::Result<StopLifecycleOutcome> {
        crate::sharing_awake::set_worker(None);
        self.clear_desired_running();
        anyhow::ensure!(
            self.update_lifecycle_lock.is_none(),
            "a signed desktop update already owns the managed-node lifecycle fence"
        );
        if let Some(error) = self.legacy_windows_stop_error.as_deref() {
            anyhow::bail!(
                "legacy desktop node reconciliation is unresolved; refusing Stop/update boundary: {error}"
            );
        }
        if self.lifecycle_lock.is_none() {
            self.lifecycle_lock = self
                .managed_data_dir
                .as_deref()
                .map(|data_dir| {
                    acquire_managed_lifecycle_lock_for_reconciliation(&data_dir.to_string_lossy())
                })
                .transpose()?;
        }
        let mut stopped = self.stop_owned_child().await?;
        let reconciliation = stop_detached_arc_node(
            self.legacy_windows_stop_context.as_ref(),
            self.managed_data_dir.as_deref(),
        )
        .await;
        let legacy_context = self.legacy_windows_stop_context.take();
        let detached = finish_legacy_reconciliation(
            &mut self.legacy_windows_stop_context,
            legacy_context,
            reconciliation,
        )?;
        stopped += detached.stopped;
        if detached.gone_unproven > 0 {
            push_log(
                &self.logs,
                "warn",
                format!(
                    "{} previously running arc-node process(es) had already exited before proving the final WAL barrier, so there was nothing to stop; the durability receipt stays armed for the normal recovery launch",
                    detached.gone_unproven
                ),
            )
            .await;
        }
        if detached.forced > 0 {
            push_log(
                &self.logs,
                "warn",
                format!(
                    "{} detached arc-node process(es) did not complete a graceful shutdown; forced termination was required after the bounded wait",
                    detached.forced
                ),
            )
            .await;
        }
        if stopped > 0 {
            self.started_at = None;
            self.active_worker_threads = None;
            self.active_model_unavailable = None;
            *self.crash_info.lock().await = None;
            push_log(
                &self.logs,
                "info",
                format!("arc-node stopped ({} managed process(es))", stopped),
            )
            .await;
        }
        let lifecycle_lock = self.lifecycle_lock.take();
        if self.child.is_none() {
            self.active_launch_plan = None;
        }
        self.refresh_durability_failure()?;
        if let Some(error) = self.durability_failure.as_deref() {
            return Err(ManagedDurabilityRecoveryRequired {
                reason: error.to_owned(),
            }
            .into());
        }
        let lifecycle_lock = lifecycle_lock
            .map(refresh_managed_lifecycle_namespace)
            .transpose()?;
        Ok(StopLifecycleOutcome {
            lifecycle_lock,
            stopped,
        })
    }

    pub async fn stop(&mut self) -> anyhow::Result<()> {
        drop(self.stop_and_retain_lifecycle_lock().await?.lifecycle_lock);
        Ok(())
    }

    pub async fn stop_for_local_mutation(&mut self) -> anyhow::Result<ManagedLifecycleLock> {
        self.stop_and_retain_lifecycle_lock()
            .await?
            .lifecycle_lock
            .ok_or_else(|| anyhow::anyhow!("managed node data directory is not configured"))
    }

    pub async fn prepare_update_relaunch(&mut self) -> anyhow::Result<()> {
        if self.update_lifecycle_lock.is_some() {
            anyhow::bail!("a signed desktop update already owns the managed-node lifecycle fence");
        }
        anyhow::ensure!(
            !self.update_handoff_started && self.update_restart_plan.is_none(),
            "a prior desktop update lifecycle transaction is unresolved"
        );

        let owned_was_running = self.child.is_some();
        let suspended = self.suspend_slow_crash_retry_for_update();
        let restart_was_desired = self.desired_running;
        anyhow::ensure!(
            !restart_was_desired || owned_was_running,
            "cannot prepare an update while exact-plan crash recovery is pending; let recovery run or explicitly stop the node first"
        );
        let result = self
            .prepare_update_relaunch_after_intent(owned_was_running, restart_was_desired)
            .await;
        if suspended && self.update_lifecycle_lock.is_none() {
            self.restore_suspended_crash_retry().await;
        }
        result
    }

    async fn prepare_update_relaunch_after_intent(
        &mut self,
        owned_was_running: bool,
        restart_was_desired: bool,
    ) -> anyhow::Result<()> {
        let restart_plan = if owned_was_running {
            Some(self.active_launch_plan.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "running managed node has no exact native launch identity; refusing the update boundary"
                )
            })?)
        } else {
            None
        };
        let outcome = self.stop_and_retain_lifecycle_lock().await?;
        let lifecycle_lock = outcome
            .lifecycle_lock
            .ok_or_else(|| anyhow::anyhow!("managed node data directory is not configured"))?;

        if outcome.stopped > 0 && (restart_plan.is_none() || outcome.stopped != 1) {
            self.update_lifecycle_lock = Some(lifecycle_lock);
            anyhow::bail!(
                "update preparation stopped {count} managed node process(es) but cannot prove one exact owned launch to restore; the node remains stopped and the lifecycle fence remains active",
                count = outcome.stopped
            );
        }
        self.update_restart_plan = restart_plan;
        self.update_restart_was_desired = restart_was_desired;
        self.update_handoff_started = false;
        self.update_lifecycle_lock = Some(lifecycle_lock);
        Ok(())
    }

    pub fn ordinary_update_boundary_is_fenced(&self) -> bool {
        if self.child.is_some() || (self.desired_running && !self.slow_crash_wait_pending()) {
            return false;
        }
        let Some(data_dir) = self.managed_data_dir.as_deref() else {
            return false;
        };
        if !data_dir.exists() {
            return false;
        }
        if matches!(node_data_directory_held(data_dir), Ok(true)) {
            return false;
        }
        if self.slow_crash_wait_pending() {
            return true;
        }
        arc_crypto::secret_file::desktop_shutdown_lifecycle_state(data_dir)
            .map_or(true, |state| !state.is_clear())
    }

    pub fn prepare_fenced_update_relaunch(&mut self) -> anyhow::Result<()> {
        if self.update_lifecycle_lock.is_some() {
            anyhow::bail!("a signed desktop update already owns the managed-node lifecycle fence");
        }
        anyhow::ensure!(
            !self.update_handoff_started && self.update_restart_plan.is_none(),
            "a prior desktop update lifecycle transaction is unresolved"
        );
        anyhow::ensure!(
            self.auto_quiescence.is_none(),
            "a previous worker drain requires abort"
        );
        anyhow::ensure!(
            self.child.is_none(),
            "the managed node is still running; quit ARC from the tray and reopen it before updating"
        );
        anyhow::ensure!(
            !self.desired_running || self.slow_crash_wait_pending(),
            "cannot prepare an update while exact-plan crash recovery is pending; let recovery run or explicitly stop the node first"
        );
        if let Some(error) = self.legacy_windows_stop_error.as_deref() {
            anyhow::bail!(
                "legacy desktop node reconciliation is unresolved; refusing the update boundary: {error}"
            );
        }
        if self.lifecycle_lock.is_some() {
            self.suspend_slow_crash_retry_for_update();
        }
        let mut lifecycle_lock = match self.lifecycle_lock.take() {
            Some(lock) => lock,
            None => {
                anyhow::ensure!(
                    !self.desired_running,
                    "cannot prepare an update while exact-plan crash recovery is pending; let recovery run or explicitly stop the node first"
                );
                let data_dir = self.managed_data_dir.as_deref().ok_or_else(|| {
                    anyhow::anyhow!("managed node data directory is not configured")
                })?;
                acquire_managed_lifecycle_lock_for_reconciliation(&data_dir.to_string_lossy())?
            }
        };
        lifecycle_lock.namespace_guard = None;
        self.update_restart_was_desired = false;
        self.update_fenced = true;
        self.update_lifecycle_lock = Some(lifecycle_lock);
        Ok(())
    }

    fn release_idle_auto_update_fence(&mut self) {
        self.update_fenced = false;
        self.update_restart_was_desired = false;
        drop(self.update_lifecycle_lock.take());
    }

    fn prepare_idle_auto_update_relaunch_with_probe<F>(
        &mut self,
        mut data_dir_held: F,
    ) -> anyhow::Result<crate::auto_update::PrepareResult>
    where
        F: FnMut(&Path) -> std::io::Result<bool>,
    {
        use crate::auto_update::PrepareResult;

        if self.child.is_some()
            || self.desired_running
            || self.lifecycle_lock.is_some()
            || self.legacy_windows_stop_context.is_some()
        {
            return Ok(PrepareResult::busy(
                "Managed node lifecycle, recovery, or legacy reconciliation is still pending",
                0,
            ));
        }
        if let Some(error) = self.legacy_windows_stop_error.as_deref() {
            anyhow::bail!(
                "legacy desktop node reconciliation is unresolved; refusing the update boundary: {error}"
            );
        }
        let Some(data_dir) = self.managed_data_dir.clone() else {
            return Ok(PrepareResult::busy(
                "The managed node data directory is not configured",
                0,
            ));
        };
        validate_configured_directory_ancestry_no_link(&data_dir)?;
        if data_dir_held(&data_dir)? {
            return Ok(PrepareResult::busy(
                "Another node still holds the managed data directory",
                0,
            ));
        }
        match probe_existing_managed_lifecycle_owner(&data_dir.to_string_lossy()) {
            Ok(()) => {}
            Err(error) if is_managed_lifecycle_contention(&error) => {
                return Ok(PrepareResult::busy(
                    "Another managed lifecycle owner currently holds the data directory",
                    0,
                ));
            }
            Err(error) => return Err(error),
        }
        if let Err(error) = self.prepare_fenced_update_relaunch() {
            if is_managed_lifecycle_contention(&error) {
                return Ok(PrepareResult::busy(
                    "Another managed lifecycle owner currently holds the data directory",
                    0,
                ));
            }
            return Err(error);
        }
        let locked_data_dir = match self.update_lifecycle_lock.as_ref() {
            Some(lock) => lock.data_dir.clone(),
            None => data_dir,
        };
        match data_dir_held(&locked_data_dir) {
            Ok(false) => Ok(PrepareResult::Prepared),
            Ok(true) => {
                self.release_idle_auto_update_fence();
                Ok(PrepareResult::busy(
                    "Another node acquired the managed data directory before the update fence settled",
                    0,
                ))
            }
            Err(error) => {
                self.release_idle_auto_update_fence();
                Err(error.into())
            }
        }
    }

    pub async fn prepare_auto_update_relaunch(
        &mut self,
    ) -> anyhow::Result<crate::auto_update::PrepareResult> {
        use crate::auto_update::PrepareResult;
        use arc_crypto::secret_file::{
            DesktopWorkerQuiescenceAction as Action, DesktopWorkerQuiescenceRequest,
            DesktopWorkerQuiescenceStatus as Status,
        };
        anyhow::ensure!(
            self.auto_quiescence.is_none(),
            "a previous worker drain requires abort"
        );
        if self.update_lifecycle_lock.is_some() || self.update_handoff_started {
            return Ok(PrepareResult::busy(
                "An updater lifecycle transaction is already pending",
                0,
            ));
        }
        let Some(pid) = self.pid() else {
            return self.prepare_idle_auto_update_relaunch_with_probe(node_data_directory_held);
        };
        let Some(nonce) = self.shutdown_control.as_ref().and_then(|c| c.receipt_nonce) else {
            return Ok(PrepareResult::busy(
                "This node does not expose authenticated worker drain",
                0,
            ));
        };
        anyhow::ensure!(
            self.lifecycle_lock.is_some() && self.active_launch_plan.is_some(),
            "managed child lacks an exact lifecycle owner"
        );
        let request = DesktopWorkerQuiescenceRequest {
            pid,
            receipt_nonce: nonce,
            request_id: rand::random(),
            action: Action::Quiesce,
            timeout_ms: 15_000,
            lease_deadline_unix_ms: worker_control_now_ms()?.saturating_add(120_000),
        };
        self.auto_quiescence = Some(request);
        if !self.publish_worker_control(request)? {
            self.auto_quiescence = None;
            return Ok(PrepareResult::busy(
                "A worker control request is already pending",
                0,
            ));
        }
        let response = self
            .wait_worker_control(request, Duration::from_secs(17), false)
            .await?;
        match response {
            Some(response) if response.status == Status::Quiesced && response.active_jobs == 0 => {
                if request
                    .lease_deadline_unix_ms
                    .saturating_sub(worker_control_now_ms()?)
                    < 60_000
                {
                    self.resume_auto_update_worker().await?;
                    return Ok(PrepareResult::busy(
                        "Worker drain lease expired before the update could start",
                        0,
                    ));
                }
                self.prepare_update_relaunch().await?;
                self.auto_quiescence = None;
                Ok(PrepareResult::Prepared)
            }
            Some(response) if matches!(response.status, Status::Busy | Status::Unsupported) => {
                self.auto_quiescence = None;
                Ok(PrepareResult::busy(
                    "Worker is busy or does not support authenticated draining",
                    response.active_jobs,
                ))
            }
            _ => {
                self.resume_auto_update_worker().await?;
                Ok(PrepareResult::busy(
                    "Worker did not confirm a complete execution drain",
                    0,
                ))
            }
        }
    }

    fn publish_worker_control(
        &self,
        request: arc_crypto::secret_file::DesktopWorkerQuiescenceRequest,
    ) -> anyhow::Result<bool> {
        let control = self
            .shutdown_control
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed worker control is absent"))?;
        let mut token = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(control.token.as_str(), token.as_mut())?;
        Ok(
            arc_crypto::secret_file::publish_desktop_worker_quiescence_request(
                &control.data_dir,
                &token,
                request,
            )?,
        )
    }

    async fn wait_worker_control(
        &self,
        request: arc_crypto::secret_file::DesktopWorkerQuiescenceRequest,
        timeout: Duration,
        resumed_only: bool,
    ) -> anyhow::Result<Option<arc_crypto::secret_file::DesktopWorkerQuiescenceResponse>> {
        let control = self
            .shutdown_control
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed worker control is absent"))?;
        let until = Instant::now() + timeout;
        loop {
            if let Some(response) =
                arc_crypto::secret_file::read_desktop_worker_quiescence_response(
                    &control.data_dir,
                    request.pid,
                    &request.receipt_nonce,
                    &request.request_id,
                )?
            {
                if !resumed_only
                    || response.status
                        == arc_crypto::secret_file::DesktopWorkerQuiescenceStatus::Resumed
                {
                    return Ok(Some(response));
                }
            }
            if Instant::now() >= until {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn resume_auto_update_worker(&mut self) -> anyhow::Result<()> {
        use arc_crypto::secret_file::{
            take_desktop_worker_quiescence_request, DesktopWorkerQuiescenceAction as Action,
        };
        let Some(mut request) = self.auto_quiescence else {
            return Ok(());
        };
        if self.pid() != Some(request.pid) {
            self.auto_quiescence = None;
            return Ok(());
        }
        let control = self
            .shutdown_control
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("managed worker control is absent"))?;
        let mut token = Zeroizing::new([0u8; 32]);
        hex::decode_to_slice(control.token.as_str(), token.as_mut())?;
        if let Some(pending) = take_desktop_worker_quiescence_request(
            &control.data_dir,
            request.pid,
            &token,
            &request.receipt_nonce,
        )? {
            anyhow::ensure!(
                pending.request_id == request.request_id,
                "another worker control request occupies the owned channel"
            );
            if pending.action == Action::Quiesce {
                self.auto_quiescence = None;
                return Ok(());
            }
        }
        request.action = Action::Resume;
        request.timeout_ms = 5_000;
        request.lease_deadline_unix_ms = worker_control_now_ms()?.saturating_add(15_000);
        anyhow::ensure!(
            self.publish_worker_control(request)?,
            "worker resume channel is occupied"
        );
        anyhow::ensure!(
            self.wait_worker_control(request, Duration::from_secs(5), true)
                .await?
                .is_some(),
            "worker resume was not acknowledged; request fence retained"
        );
        self.auto_quiescence = None;
        Ok(())
    }

    pub fn begin_update_handoff(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.update_lifecycle_lock.is_some(),
            "cannot begin updater handoff without a prepared lifecycle fence"
        );
        anyhow::ensure!(
            self.child.is_none(),
            "cannot begin updater handoff while an owned node is live"
        );
        anyhow::ensure!(
            !self.update_handoff_started,
            "updater handoff has already begun"
        );
        self.update_handoff_started = true;
        self.update_suspended_crash_retry = None;
        Ok(())
    }

    pub fn refuse_start_during_update(&self) -> Result<(), String> {
        if self.update_lifecycle_lock.is_some() || self.update_handoff_started {
            return Err(UPDATE_HOLDS_NODE.to_owned());
        }
        Ok(())
    }

    pub async fn abort_update_relaunch(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.update_handoff_started,
            "cannot abort after updater handoff has begun"
        );
        self.resume_auto_update_worker().await?;
        if self.update_lifecycle_lock.is_none() {
            return Ok(());
        }
        if self.update_fenced {
            debug_assert!(!self.update_handoff_started);
            let lease = self.update_lifecycle_lock.take();
            self.update_fenced = false;
            if self.update_suspended_crash_retry.is_some() {
                self.lifecycle_lock = lease;
                self.restore_suspended_crash_retry().await;
            }
            return Ok(());
        }
        anyhow::ensure!(
            !self.update_handoff_started,
            "cannot abort or resume the old node after updater handoff has begun"
        );
        anyhow::ensure!(
            self.child.is_none(),
            "cannot release update lifecycle fence while an owned node is live"
        );

        let legacy_context = self.legacy_windows_stop_context.take();
        let reconciliation =
            stop_detached_arc_node(legacy_context.as_ref(), self.managed_data_dir.as_deref()).await;
        let detached = finish_legacy_reconciliation(
            &mut self.legacy_windows_stop_context,
            legacy_context,
            reconciliation,
        )?;
        anyhow::ensure!(
            detached.forced == 0,
            "cannot release update lifecycle fence after an unproven forced stop"
        );
        self.refresh_durability_failure()?;
        if let Some(error) = self.durability_failure.as_deref() {
            return Err(ManagedDurabilityRecoveryRequired {
                reason: error.to_owned(),
            }
            .into());
        }

        let Some(restart_plan) = self.update_restart_plan.take() else {
            let lease = self.update_lifecycle_lock.take();
            self.update_handoff_started = false;
            self.update_restart_was_desired = false;
            if self.update_suspended_crash_retry.is_some() {
                self.lifecycle_lock = lease;
                self.restore_suspended_crash_retry().await;
            }
            return Ok(());
        };
        let lifecycle_lock = self
            .update_lifecycle_lock
            .take()
            .expect("checked update lifecycle lock above");
        let resources = TestnetResources {
            seeds_file: Some(restart_plan.seeds.path.clone()),
            genesis_file: Some(restart_plan.genesis.path.clone()),
        };
        let result = self
            .start_while_lifecycle_locked(
                &restart_plan.config,
                &restart_plan.validator_keyfile.path,
                &resources,
                &lifecycle_lock,
                Some(&restart_plan),
                false,
            )
            .await
            .map_err(ManagedLaunchError::into_anyhow);
        match result {
            Ok(()) => {
                self.lifecycle_lock = Some(lifecycle_lock);
                self.desired_running = self.update_restart_was_desired;
                self.update_restart_was_desired = false;
                self.update_handoff_started = false;
                self.note_successful_spawn().await;
                Ok(())
            }
            Err(error) => {
                self.update_lifecycle_lock = Some(lifecycle_lock);
                self.update_restart_plan = Some(restart_plan);
                Err(error.context(
                    "could not safely restore the exact pre-update node; the node remains stopped, the update lifecycle fence remains active, and a manual restart is required",
                ))
            }
        }
    }

    pub async fn restart(
        &mut self,
        config: &NodeConfig,
        validator_keyfile: &Path,
        resources: &TestnetResources,
    ) -> anyhow::Result<()> {
        self.stop().await?;
        let lifecycle_lock = acquire_managed_lifecycle_lock(&config.data_dir)?;
        self.start(config, validator_keyfile, resources, lifecycle_lock)
            .await
    }

    pub async fn logs_snapshot(&self, limit: usize) -> Vec<LogEntry> {
        let guard = self.logs.lock().await;
        let n = guard.len().min(limit);
        guard
            .iter()
            .rev()
            .take(n)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
}

async fn terminate_owned_child(
    child: &mut Child,
    shutdown_control: Option<&mut DesktopShutdownControl>,
    graceful_timeout: Duration,
) -> anyhow::Result<ChildStopOutcome> {
    if let Some(status) = child
        .try_wait()
        .map_err(|error| anyhow::anyhow!("failed to inspect managed arc-node process: {error}"))?
    {
        anyhow::ensure!(
            status.success(),
            "managed arc-node exited with {status} before the shutdown boundary; final WAL durability was not proven"
        );
        if let Some(control) = shutdown_control.as_deref() {
            anyhow::ensure!(
                control.validate_clean_ack()?,
                "managed arc-node exited successfully but did not publish its authenticated clean shutdown ACK"
            );
            control.consume_clean_ack()?;
        }
        return Ok(ChildStopOutcome {
            forced_reason: None,
        });
    }

    let control = shutdown_control
        .ok_or_else(|| anyhow::anyhow!("managed node has no private durable shutdown control"))?;
    control.ensure_receipt_armed()?;
    anyhow::ensure!(
        control.validate_armed_receipt()?,
        "managed-node shutdown receipt disappeared before request publication"
    );
    if let Err(error) = request_graceful_stop(child, Some(control)) {
        return Err(undelivered_stop_error(child, error));
    }
    let forced_reason = match tokio::time::timeout(graceful_timeout, child.wait()).await {
        Ok(Ok(status)) => {
            anyhow::ensure!(
                status.success(),
                "managed arc-node exited with {status} after the authenticated shutdown request; final WAL durability was not proven"
            );
            anyhow::ensure!(
                control.validate_clean_ack()?,
                "managed arc-node exited successfully but did not publish its authenticated clean shutdown ACK"
            );
            control.consume_clean_ack()?;
            return Ok(ChildStopOutcome {
                forced_reason: None,
            });
        }
        Ok(Err(error)) => {
            return Err(anyhow::anyhow!(
                "waiting for graceful managed arc-node exit failed: {error}"
            ));
        }
        Err(_) => format!(
            "the process remained alive for {} seconds after the authenticated graceful request",
            graceful_timeout.as_secs_f32()
        ),
    };

    if let Some(status) = child.try_wait().map_err(|error| {
        anyhow::anyhow!("failed to re-inspect managed arc-node process: {error}")
    })? {
        anyhow::ensure!(
            status.success(),
            "managed arc-node exited with {status} after the authenticated shutdown request; final WAL durability was not proven"
        );
        anyhow::ensure!(
            control.validate_clean_ack()?,
            "managed arc-node exited successfully but did not publish its authenticated clean shutdown ACK"
        );
        control.consume_clean_ack()?;
        return Ok(ChildStopOutcome {
            forced_reason: None,
        });
    } else {
        child.start_kill().map_err(|error| {
            anyhow::anyhow!(
                "failed to force-stop managed arc-node process after {forced_reason}: {error}"
            )
        })?;
        match tokio::time::timeout(FORCE_STOP_TIMEOUT, child.wait()).await {
            Ok(Ok(_status)) => {}
            Ok(Err(error)) => {
                anyhow::bail!("forced arc-node process could not be reaped: {error}")
            }
            Err(_) => anyhow::bail!(
                "timed out after {} seconds reaping the force-stopped arc-node process",
                FORCE_STOP_TIMEOUT.as_secs()
            ),
        }
    }
    anyhow::bail!(
        "managed arc-node required force termination after {forced_reason}; its unproven receipt remains armed and the updater boundary is blocked"
    )
}

#[derive(Debug)]
struct OwnedNodeExitedBeforeStop {
    status: String,
}

impl std::fmt::Display for OwnedNodeExitedBeforeStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "arc-node had already exited ({}) before ARC could deliver its authenticated stop request, so there was nothing to stop; it never proved its final WAL barrier, so its durability receipt stays armed for recovery",
            self.status
        )
    }
}

impl std::error::Error for OwnedNodeExitedBeforeStop {}

fn undelivered_stop_error(child: &mut Child, error: anyhow::Error) -> anyhow::Error {
    match child.try_wait() {
        Ok(Some(status)) => anyhow::Error::new(OwnedNodeExitedBeforeStop {
            status: status.to_string(),
        }),
        Ok(None) | Err(_) => error.context(
            "the platform graceful-stop request failed; refusing an unauthenticated force-stop",
        ),
    }
}

#[cfg(unix)]
fn request_graceful_stop(
    child: &Child,
    shutdown_control: Option<&DesktopShutdownControl>,
) -> anyhow::Result<()> {
    let target_pid = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("managed process has no live PID"))?;
    write_desktop_shutdown_request(
        shutdown_control.ok_or_else(|| {
            anyhow::anyhow!("managed Unix node has no authenticated shutdown control")
        })?,
        target_pid,
    )
}

#[cfg(windows)]
fn request_graceful_stop(
    child: &Child,
    shutdown_control: Option<&DesktopShutdownControl>,
) -> anyhow::Result<()> {
    let target_pid = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("managed process has no live PID"))?;
    write_desktop_shutdown_request(
        shutdown_control.ok_or_else(|| {
            anyhow::anyhow!("managed Windows node has no authenticated shutdown control")
        })?,
        target_pid,
    )
}

#[cfg(not(any(unix, windows)))]
fn request_graceful_stop(
    _child: &Child,
    _shutdown_control: Option<&DesktopShutdownControl>,
) -> anyhow::Result<()> {
    anyhow::bail!("this platform exposes no supported graceful process signal")
}

pub(crate) fn effective_launch_config(config: &NodeConfig) -> std::borrow::Cow<'_, NodeConfig> {
    effective_launch_config_for_ram(config, crate::hardware::compute_capacity().0)
}

pub(crate) fn effective_launch_config_for_ram(
    config: &NodeConfig,
    ram_gb: u64,
) -> std::borrow::Cow<'_, NodeConfig> {
    if crate::commands::tier_for_ram_gb(ram_gb) == "none" && config.model_path.is_some() {
        tracing::warn!(
            ram_gb,
            "below the model RAM minimum; launching as an observer without the model or worker flags; saved settings are unchanged"
        );
        return std::borrow::Cow::Owned(NodeConfig {
            role: "observer".into(),
            model_path: None,
            ..config.clone()
        });
    }
    if config.role == "worker"
        && config.model_path.is_some()
        && !crate::commands::compute_contribution_enabled(config)
    {
        std::borrow::Cow::Owned(NodeConfig {
            role: "observer".into(),
            model_path: None,
            ..config.clone()
        })
    } else {
        std::borrow::Cow::Borrowed(config)
    }
}

fn validate_nonzero_hex64(value: &str, name: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        value.len() == 64
            && value
                .as_bytes()
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)),
        "pinned shard {name} must contain exactly 64 lowercase hexadecimal characters"
    );
    let decoded =
        hex::decode(value).with_context(|| format!("invalid pinned shard {name} hex encoding"))?;
    anyhow::ensure!(
        decoded.len() == 32 && decoded.iter().any(|&byte| byte != 0),
        "pinned shard {name} must decode to a nonzero 32-byte hash"
    );
    Ok(())
}

impl PinnedShardCoordinator {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.coordinator_url.is_empty() && self.coordinator_url == self.coordinator_url.trim(),
            "pinned shard coordinator URL must be trimmed and non-empty"
        );
        let parsed = reqwest::Url::parse(self.coordinator_url)
            .context("invalid pinned shard coordinator URL")?;
        anyhow::ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && matches!(parsed.path(), "" | "/"),
            "pinned shard coordinator URL must be a bare origin without credentials, path, query, or fragment"
        );
        if self.allow_insecure_for_loopback {
            anyhow::ensure!(
                cfg!(test),
                "production shard coordinator pins must require HTTPS"
            );
            anyhow::ensure!(
                parsed.scheme() == "http"
                    && matches!(parsed.host_str(), Some("127.0.0.1") | Some("[::1]")),
                "loopback shard coordinator URL must use http://127.0.0.1 or http://[::1]"
            );
        } else {
            anyhow::ensure!(
                parsed.scheme() == "https"
                    && parsed.host_str().is_some_and(|host| !host.is_empty()),
                "pinned shard coordinator URL must use HTTPS"
            );
        }
        validate_nonzero_hex64(self.coordinator_id, "coordinator_id")?;
        validate_nonzero_hex64(self.transaction_domain, "transaction_domain")?;
        validate_nonzero_hex64(self.expected_model_id, "expected_model_id")?;
        Ok(())
    }
}

fn shard_working_set_budget_bytes(visible_ram_bytes: u64) -> anyhow::Result<u64> {
    let after_reserve = visible_ram_bytes
        .checked_sub(SHARD_MIN_AVAILABLE_RESERVE_BYTES)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "visible memory ({visible_ram_bytes} bytes) does not exceed the mandatory {} byte reserve for partial-shard worker admission",
                SHARD_MIN_AVAILABLE_RESERVE_BYTES
            )
        })?;
    let budget = after_reserve.min(visible_ram_bytes / 2);
    anyhow::ensure!(
        budget >= SHARD_MIN_WORKING_SET_BYTES,
        "derived partial-shard working-set budget ({budget} bytes from {visible_ram_bytes} visible bytes) is below the {} byte minimum",
        SHARD_MIN_WORKING_SET_BYTES
    );
    Ok(budget)
}

fn resolve_managed_compute_launch_mode(
    config: &NodeConfig,
    visible_ram_bytes: u64,
    recovery_launch: bool,
    resume_compute_mode: Option<&ManagedComputeLaunchMode>,
    shard_pin: Option<PinnedShardCoordinator>,
) -> anyhow::Result<ManagedComputeLaunchMode> {
    if recovery_launch {
        return Ok(ManagedComputeLaunchMode::Observer);
    }
    let worker_ready = config.role == "worker"
        && config.model_path.is_some()
        && crate::commands::compute_contribution_enabled(config);
    if let Some(captured_mode) = resume_compute_mode {
        if !worker_ready {
            return Ok(ManagedComputeLaunchMode::Observer);
        }
        if let ManagedComputeLaunchMode::CommunityShardWorker {
            pin,
            max_working_set_bytes,
        } = captured_mode
        {
            pin.validate()?;
            anyhow::ensure!(
                *max_working_set_bytes >= SHARD_MIN_WORKING_SET_BYTES,
                "captured partial-shard working-set budget is below the minimum"
            );
            anyhow::ensure!(
                *max_working_set_bytes <= shard_working_set_budget_bytes(visible_ram_bytes)?,
                "captured partial-shard budget exceeds current visible memory; restart with a freshly admitted launch plan"
            );
        }
        return Ok(captured_mode.clone());
    }
    if !worker_ready {
        return Ok(ManagedComputeLaunchMode::Observer);
    }
    if let Some(pin) = shard_pin {
        pin.validate()?;
        let max_working_set_bytes = shard_working_set_budget_bytes(visible_ram_bytes)?;
        return Ok(ManagedComputeLaunchMode::CommunityShardWorker {
            pin,
            max_working_set_bytes,
        });
    }
    Ok(ManagedComputeLaunchMode::FullIntegerWorker)
}

fn resolve_launch_worker_threads(
    config: &NodeConfig,
    launch_mode: &ManagedComputeLaunchMode,
    logical_cores: u32,
) -> Option<u32> {
    match launch_mode {
        ManagedComputeLaunchMode::CommunityShardWorker { .. } => {
            let max_threads = logical_cores.clamp(1, SHARD_MAX_WORKER_THREADS);
            Some(
                config
                    .worker_threads
                    .filter(|n| *n > 0)
                    .unwrap_or(SHARD_DEFAULT_WORKER_THREADS)
                    .min(max_threads),
            )
        }
        ManagedComputeLaunchMode::FullIntegerWorker | ManagedComputeLaunchMode::Observer => {
            config.worker_threads.filter(|n| *n > 0)
        }
    }
}

fn resolve_binary_launch_capabilities_with<F>(
    binary: &Path,
    launch_mode: &ManagedComputeLaunchMode,
    recovery_launch: bool,
    mut supports_flag: F,
) -> anyhow::Result<ResolvedComputeLaunch>
where
    F: FnMut(&str) -> bool,
{
    match launch_mode {
        ManagedComputeLaunchMode::Observer => {
            let supports_no_community = supports_flag("--no-community");
            let supports_no_model_autodiscovery = supports_flag("--no-model-autodiscovery");
            if supports_no_community && supports_no_model_autodiscovery {
                return Ok(ResolvedComputeLaunch::Observer(
                    ObserverIsolationCapabilities::Guarded,
                ));
            }
            if recovery_launch {
                return Ok(ResolvedComputeLaunch::Observer(
                    ObserverIsolationCapabilities::LegacyDurabilityRecovery {
                        supports_no_community,
                        supports_no_model_autodiscovery,
                    },
                ));
            }
            let mut missing = Vec::new();
            if !supports_no_community {
                missing.push("--no-community");
            }
            if !supports_no_model_autodiscovery {
                missing.push("--no-model-autodiscovery");
            }
            anyhow::bail!(
                "arc-node at {} lacks observer isolation flag(s) {}; update arc-node before starting observer mode so default-path model auto-discovery and community registration stay disabled",
                binary.display(),
                missing.join(", "),
            );
        }
        ManagedComputeLaunchMode::FullIntegerWorker => {
            if !supports_flag("--community-rpc-url") {
                anyhow::bail!(
                    "this arc-node predates secure community RPC origins; update arc-node before starting community mode"
                );
            }
            if !supports_flag("--full-integer-worker") {
                anyhow::bail!(
                    "this arc-node cannot run a deterministic community worker without announcing an overlapping shard; update arc-node before starting worker mode"
                );
            }
            Ok(ResolvedComputeLaunch::FullIntegerWorker)
        }
        ManagedComputeLaunchMode::CommunityShardWorker {
            pin,
            max_working_set_bytes,
        } => {
            for &flag in REQUIRED_COMMUNITY_SHARD_WORKER_FLAGS {
                if !supports_flag(flag) {
                    anyhow::bail!(
                        "arc-node at {} lacks integrated partial-shard worker flag {flag}; update arc-node before starting partial-shard worker mode",
                        binary.display()
                    );
                }
            }
            if pin.allow_insecure_for_loopback
                && !supports_flag("--community-shard-allow-insecure-for-loopback")
            {
                anyhow::bail!(
                    "arc-node at {} lacks integrated partial-shard loopback flag --community-shard-allow-insecure-for-loopback; update arc-node before starting partial-shard worker mode",
                    binary.display()
                );
            }
            Ok(ResolvedComputeLaunch::CommunityShardWorker {
                pin: *pin,
                max_working_set_bytes: *max_working_set_bytes,
            })
        }
    }
}

fn keep_awake_during_jobs_for_mode(
    config: &NodeConfig,
    launch_mode: &ManagedComputeLaunchMode,
) -> bool {
    !matches!(launch_mode, ManagedComputeLaunchMode::Observer)
        && keep_awake_during_jobs_requested(config)
}

fn append_compute_launch_args_for_launch(
    cmd: &mut Command,
    config: &NodeConfig,
    resolved_launch: &ResolvedComputeLaunch,
) {
    match resolved_launch {
        ResolvedComputeLaunch::Observer(isolation) => isolation.append_args(cmd),
        ResolvedComputeLaunch::FullIntegerWorker => append_compute_launch_args(cmd, config),
        ResolvedComputeLaunch::CommunityShardWorker {
            pin,
            max_working_set_bytes,
        } => {
            cmd.arg("--community-shard-worker")
                .arg("--community-shard-coordinator-url")
                .arg(pin.coordinator_url)
                .arg("--community-shard-coordinator-id")
                .arg(pin.coordinator_id)
                .arg("--community-shard-transaction-domain")
                .arg(pin.transaction_domain)
                .arg("--community-shard-expected-model-id")
                .arg(pin.expected_model_id)
                .arg("--community-shard-max-working-set-bytes")
                .arg(max_working_set_bytes.to_string());
            if pin.allow_insecure_for_loopback {
                cmd.arg("--community-shard-allow-insecure-for-loopback");
            }
            if let Some(model) = &config.model_path {
                cmd.arg("--model").arg(model);
            }
        }
    }
}

fn append_compute_launch_args(cmd: &mut Command, config: &NodeConfig) {
    if config.role == "worker" && config.model_path.is_some() {
        cmd.arg("--community-mode").arg("--full-integer-worker");
        for origin in crate::rpc_client::PRODUCTION_RPC_ORIGINS {
            cmd.arg("--community-rpc-url").arg(origin);
        }
    }
    if let Some(model) = &config.model_path {
        cmd.arg("--model").arg(model);
    }
}

fn keep_awake_during_jobs_requested(config: &NodeConfig) -> bool {
    config.role == "worker"
        && config.model_path.is_some()
        && config.prevent_sleep_during_jobs == Some(true)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModelPreflight {
    reason: ModelUnavailableReason,
    shown_path: String,
    detail: Option<String>,
}

impl ModelPreflight {
    fn check(path: &Path) -> Option<Self> {
        let unavailable = |reason: ModelUnavailableReason, detail: Option<String>| {
            Some(Self {
                reason,
                shown_path: paths::display_with_home_redacted(path),
                detail,
            })
        };
        match path.try_exists() {
            Ok(false) => return unavailable(ModelUnavailableReason::NotFound, None),
            Err(error) => {
                return unavailable(ModelUnavailableReason::Unreadable, Some(error.to_string()));
            }
            Ok(true) => {}
        }
        match std::fs::File::open(path).and_then(|file| file.metadata()) {
            Ok(metadata) if metadata.is_file() => None,
            Ok(_) => unavailable(
                ModelUnavailableReason::Unreadable,
                Some("it is not a regular file".into()),
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                unavailable(ModelUnavailableReason::NotFound, None)
            }
            Err(error) => unavailable(ModelUnavailableReason::Unreadable, Some(error.to_string())),
        }
    }

    fn log_message(&self) -> String {
        match self.reason {
            ModelUnavailableReason::NotFound => format!(
                "model file not found at {}; local compute is off for this run and the node starts as an observer (no worker flags, no --model). Restore the file, or re-download the model in Settings. Saved settings are unchanged.",
                self.shown_path
            ),
            ModelUnavailableReason::Unreadable => format!(
                "model file at {} cannot be read ({}); local compute is off for this run and the node starts as an observer (no worker flags, no --model). Check the file and its permissions, or re-download the model in Settings. Saved settings are unchanged.",
                self.shown_path,
                self.detail.as_deref().unwrap_or("unknown error")
            ),
        }
    }
}

fn expand_launch_model_path(config: &mut std::borrow::Cow<'_, NodeConfig>, home: &Path) {
    let Some(saved) = config.model_path.as_deref() else {
        return;
    };
    if saved == "~" || saved.starts_with("~/") {
        let expanded = paths::expand_tilde_in(saved, home);
        config.to_mut().model_path = Some(expanded.to_string_lossy().into_owned());
    }
}

fn drop_unavailable_model(config: &mut std::borrow::Cow<'_, NodeConfig>) -> Option<ModelPreflight> {
    expand_launch_model_path(config, &paths::home_dir());
    let preflight = ModelPreflight::check(Path::new(config.model_path.as_deref()?))?;
    config.to_mut().model_path = None;
    Some(preflight)
}

pub(crate) fn configured_model_unavailable(config: &NodeConfig) -> Option<ModelUnavailableReason> {
    let path = config.model_path.as_deref()?;
    ModelPreflight::check(&paths::expand_tilde(path)).map(|preflight| preflight.reason)
}

pub(crate) async fn push_log(logs: &Arc<Mutex<VecDeque<LogEntry>>>, level: &str, message: String) {
    let entry = LogEntry {
        id: format!("log-{}", uuid_like()),
        timestamp: chrono::Utc::now().timestamp_millis(),
        level: level.into(),
        message,
    };
    let mut guard = logs.lock().await;
    if guard.len() == LOG_RING_SIZE {
        guard.pop_front();
    }
    guard.push_back(entry);
}

fn uuid_like() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 6];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn classify_level(line: &str) -> &'static str {
    let lower = line.to_ascii_lowercase();
    if lower.contains("error") || lower.contains("panic") {
        "error"
    } else if lower.contains("warn") {
        "warn"
    } else if lower.contains(" ok ") || lower.contains("✓") {
        "ok"
    } else {
        "info"
    }
}

pub fn env_binary_override() -> Option<PathBuf> {
    for key in ["ARC_NODE_BIN", "ARC_NODE_BINARY"] {
        if let Some(v) = std::env::var_os(key) {
            if !v.is_empty() {
                return Some(PathBuf::from(v));
            }
        }
    }
    None
}

pub fn dev_build_binary() -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        "arc-node.exe"
    } else {
        "arc-node"
    };

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("..").join(".."));
        roots.push(cwd.join(".."));
        roots.push(cwd.clone());
    }
    if let Ok(exe) = std::env::current_exe() {
        roots.extend(exe.ancestors().take(8).map(PathBuf::from));
    }

    for root in roots {
        let cand = root.join("target").join("release").join(exe_name);
        if cand.is_file() {
            return Some(cand.canonicalize().unwrap_or(cand));
        }
    }
    None
}

fn resolve_binary() -> anyhow::Result<PathBuf> {
    if let Some(p) = env_binary_override() {
        return Ok(p);
    }

    let managed = managed_binary_path();
    if managed.exists() {
        return Ok(managed);
    }

    if let Some(p) = dev_build_binary() {
        return Ok(p);
    }

    if let Ok(p) = which_on_path("arc-node") {
        return Ok(p);
    }

    Err(anyhow::anyhow!(
        "arc-node binary not found. Looked at $ARC_NODE_BIN, {}, ./target/release/arc-node in this checkout, and PATH. \
         Build one with `cargo build --release -p arc-node`, or set ARC_NODE_BIN to an existing binary.",
        managed.display()
    ))
}

fn required_testnet_resources(resources: &TestnetResources) -> anyhow::Result<(&Path, &Path)> {
    let seeds = resources.seeds_file.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "ARC refused to start because signed bundle resource testnet-seeds.txt is missing"
        )
    })?;
    let genesis = resources.genesis_file.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "ARC refused to start because signed bundle resource genesis.toml is missing"
        )
    })?;

    require_regular_bundle_resource(seeds, "testnet-seeds.txt")?;
    require_regular_bundle_resource(genesis, "genesis.toml")?;
    Ok((seeds, genesis))
}

fn require_regular_bundle_resource(path: &Path, name: &str) -> anyhow::Result<()> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        anyhow::anyhow!(
            "ARC refused to start because signed bundle resource {name} at {} cannot be inspected: {error}",
            path.display()
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        anyhow::bail!(
            "ARC refused to start because signed bundle resource {name} at {} is not a regular file",
            path.display()
        );
    }
    Ok(())
}

#[cfg(windows)]
fn windows_binary_file_identity(path: &Path) -> Option<String> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };

    let file = std::fs::File::open(path).ok()?;
    let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut information) } == 0 {
        return None;
    }
    let file_index =
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow);
    Some(format!("{}:{file_index}", information.dwVolumeSerialNumber))
}

const BINARY_HELP_CACHE_MAX_ENTRIES: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BinaryHelpCacheKey {
    canonical_path: PathBuf,
    stable_identity: String,
    len: u64,
    modified_nanos: Option<u128>,
    created_nanos: Option<u128>,
}

#[derive(Debug)]
enum BinaryHelpProbeError {
    Metadata {
        binary: PathBuf,
        error: std::io::Error,
    },
    NotRegularFile {
        binary: PathBuf,
    },
    #[cfg(windows)]
    MissingFileIdentity {
        binary: PathBuf,
    },
    Bounded {
        binary: PathBuf,
        error: crate::bounded_probe::BoundedProbeError,
    },
    NonZeroExit {
        binary: PathBuf,
        status: std::process::ExitStatus,
    },
}

impl std::fmt::Display for BinaryHelpProbeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Metadata { binary, error } => write!(
                formatter,
                "cannot inspect arc-node binary {}: {error}",
                binary.display()
            ),
            Self::NotRegularFile { binary } => write!(
                formatter,
                "arc-node binary {} is not a regular file",
                binary.display()
            ),
            #[cfg(windows)]
            Self::MissingFileIdentity { binary } => write!(
                formatter,
                "cannot establish Windows file identity for arc-node binary {}",
                binary.display()
            ),
            Self::Bounded { binary, error } => write!(
                formatter,
                "capability probe (`--help`) failed for arc-node at {}: {error}",
                binary.display()
            ),
            Self::NonZeroExit { binary, status } => write!(
                formatter,
                "arc-node at {} exited with {status} during `--help` capability probe",
                binary.display()
            ),
        }
    }
}

impl std::error::Error for BinaryHelpProbeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Metadata { error, .. } => Some(error),
            Self::Bounded { error, .. } => Some(error),
            Self::NotRegularFile { .. } | Self::NonZeroExit { .. } => None,
            #[cfg(windows)]
            Self::MissingFileIdentity { .. } => None,
        }
    }
}

fn binary_help_cache_key(binary: &Path) -> Result<BinaryHelpCacheKey, BinaryHelpProbeError> {
    let canonical_path = binary
        .canonicalize()
        .map_err(|error| BinaryHelpProbeError::Metadata {
            binary: binary.to_path_buf(),
            error,
        })?;
    let metadata =
        std::fs::metadata(&canonical_path).map_err(|error| BinaryHelpProbeError::Metadata {
            binary: canonical_path.clone(),
            error,
        })?;
    if !metadata.is_file() {
        return Err(BinaryHelpProbeError::NotRegularFile {
            binary: canonical_path,
        });
    }
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos());
    let created_nanos = metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos());
    #[cfg(unix)]
    let stable_identity = {
        use std::os::unix::fs::MetadataExt as _;
        format!("{}:{}", metadata.dev(), metadata.ino())
    };
    #[cfg(windows)]
    let stable_identity = windows_binary_file_identity(&canonical_path).ok_or_else(|| {
        BinaryHelpProbeError::MissingFileIdentity {
            binary: canonical_path.clone(),
        }
    })?;
    #[cfg(not(any(unix, windows)))]
    let stable_identity = String::from("unsupported");
    Ok(BinaryHelpCacheKey {
        canonical_path,
        stable_identity,
        len: metadata.len(),
        modified_nanos,
        created_nanos,
    })
}

fn parse_cli_help_tokens(stdout: &[u8]) -> std::collections::HashSet<String> {
    String::from_utf8_lossy(stdout)
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .collect()
}

type BinaryHelpCache =
    std::collections::HashMap<BinaryHelpCacheKey, Arc<std::collections::HashSet<String>>>;

fn binary_help_cache() -> &'static std::sync::Mutex<BinaryHelpCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<BinaryHelpCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn probe_binary_help_tokens_with_limits(
    binary: &Path,
    timeout: Duration,
    max_stdout_bytes: usize,
) -> Result<Arc<std::collections::HashSet<String>>, BinaryHelpProbeError> {
    let key = binary_help_cache_key(binary)?;
    let cache = binary_help_cache();
    if let Ok(guard) = cache.lock() {
        if let Some(tokens) = guard.get(&key) {
            return Ok(Arc::clone(tokens));
        }
    }

    let output = crate::bounded_probe::run_bounded_stdout_command(
        &key.canonical_path,
        &["--help"],
        timeout,
        max_stdout_bytes,
    )
    .map_err(|error| BinaryHelpProbeError::Bounded {
        binary: key.canonical_path.clone(),
        error,
    })?;
    if !output.status.success() {
        return Err(BinaryHelpProbeError::NonZeroExit {
            binary: key.canonical_path,
            status: output.status,
        });
    }

    let tokens = Arc::new(parse_cli_help_tokens(&output.stdout));
    if binary_help_cache_key(&key.canonical_path).ok().as_ref() == Some(&key) {
        if let Ok(mut guard) = cache.lock() {
            if guard.len() >= BINARY_HELP_CACHE_MAX_ENTRIES {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&tokens));
        }
    }
    Ok(tokens)
}

fn probe_binary_help_tokens(
    binary: &Path,
) -> Result<Arc<std::collections::HashSet<String>>, BinaryHelpProbeError> {
    probe_binary_help_tokens_with_limits(
        binary,
        crate::bounded_probe::DEFAULT_PROBE_TIMEOUT,
        crate::bounded_probe::DEFAULT_PROBE_MAX_STDOUT_BYTES,
    )
}

#[cfg(any(windows, test))]
pub fn binary_supports_flag(binary: &Path, flag: &str) -> bool {
    probe_binary_help_tokens(binary)
        .map(|tokens| tokens.contains(flag))
        .unwrap_or(false)
}

fn unique_command_flag_value<'a>(
    command: &'a [std::ffi::OsString],
    flag: &str,
) -> Option<&'a std::ffi::OsStr> {
    let flag = std::ffi::OsStr::new(flag);
    let mut values = command
        .windows(2)
        .filter(|pair| pair[0] == flag)
        .map(|pair| pair[1].as_os_str());
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

#[cfg(any(unix, windows, test))]
fn desktop_shutdown_control_from_command(
    command: &[std::ffi::OsString],
) -> anyhow::Result<Option<DesktopShutdownControl>> {
    let token_flag = std::ffi::OsStr::new("--desktop-shutdown-token-file");
    let token_occurrences = command.iter().filter(|value| *value == token_flag).count();
    if token_occurrences == 0 {
        return Ok(None);
    }
    anyhow::ensure!(
        token_occurrences == 1,
        "managed desktop shutdown capability flag is duplicated"
    );
    let token_file_arg = unique_command_flag_value(command, "--desktop-shutdown-token-file")
        .ok_or_else(|| anyhow::anyhow!("managed desktop shutdown capability has no value"))?;
    let data_flag = std::ffi::OsStr::new("--data-dir");
    anyhow::ensure!(
        command.iter().filter(|value| *value == data_flag).count() == 1,
        "managed desktop shutdown capability requires exactly one data directory"
    );
    let data_dir_arg = unique_command_flag_value(command, "--data-dir")
        .ok_or_else(|| anyhow::anyhow!("managed desktop data directory has no value"))?;
    let raw_data_dir = Path::new(data_dir_arg);
    let raw_token_file = Path::new(token_file_arg);
    let Some(raw_control_dir) = raw_token_file.parent() else {
        anyhow::bail!("managed desktop shutdown capability has no parent directory");
    };
    if raw_token_file.file_name() != Some(std::ffi::OsStr::new(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME))
        || raw_control_dir.file_name()
            != Some(std::ffi::OsStr::new(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME))
    {
        anyhow::bail!("managed desktop shutdown capability has an unexpected path shape");
    }
    let data_dir = raw_data_dir.canonicalize().with_context(|| {
        format!(
            "cannot recover exact managed desktop data directory {}",
            raw_data_dir.display()
        )
    })?;
    let expected_control_dir = data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let control_dir = raw_control_dir.canonicalize().with_context(|| {
        format!(
            "cannot recover advertised desktop shutdown control directory {}",
            raw_control_dir.display()
        )
    })?;
    if control_dir != expected_control_dir {
        anyhow::bail!("managed desktop shutdown capability is not bound to its data directory");
    }
    let token_file = raw_token_file.canonicalize().with_context(|| {
        format!(
            "cannot recover exact managed desktop shutdown token {}",
            raw_token_file.display()
        )
    })?;
    let expected_token_file = control_dir.join(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
    anyhow::ensure!(
        token_file == expected_token_file,
        "exact managed desktop shutdown token changed identity"
    );
    read_desktop_shutdown_control(&token_file)
        .map(Some)
        .with_context(|| {
            format!(
                "cannot recover exact managed desktop shutdown control {}",
                token_file.display()
            )
        })
}

fn constant_time_legacy_seed_eq(candidate: &std::ffi::OsStr, expected: &Zeroizing<String>) -> bool {
    let Some(candidate) = candidate.to_str() else {
        return false;
    };
    let candidate = candidate.trim().as_bytes();
    let expected = expected.trim().as_bytes();
    if candidate.len() > LEGACY_VALIDATOR_SEED_MAX_BYTES
        || expected.len() > LEGACY_VALIDATOR_SEED_MAX_BYTES
    {
        return false;
    }
    let mut difference = candidate.len() ^ expected.len();
    for index in 0..LEGACY_VALIDATOR_SEED_MAX_BYTES {
        let left = candidate.get(index).copied().unwrap_or(0);
        let right = expected.get(index).copied().unwrap_or(0);
        difference |= usize::from(left ^ right);
    }
    difference == 0
}

pub(crate) fn canonical_process_path(
    value: &std::ffi::OsStr,
    process_cwd: Option<&Path>,
) -> Option<PathBuf> {
    let path = Path::new(value);
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        process_cwd?.join(path)
    };
    resolved.canonicalize().ok()
}

fn legacy_packaged_resource_matches(
    value: &std::ffi::OsStr,
    process_cwd: Option<&Path>,
    current_signed_resource: &Path,
    expected_name: &str,
) -> bool {
    if let Some(canonical) = canonical_process_path(value, process_cwd) {
        return canonical == current_signed_resource;
    }
    let path = Path::new(value);
    path.file_name() == Some(std::ffi::OsStr::new(expected_name))
        && path.parent().and_then(Path::file_name) == Some(std::ffi::OsStr::new("resources"))
}

fn legacy_windows_command_matches(
    command: &[std::ffi::OsString],
    process_cwd: Option<&Path>,
    context: &LegacyWindowsStopContext,
) -> bool {
    use std::collections::HashMap;

    if unique_command_flag_value(command, "--desktop-shutdown-token-file").is_some() {
        return false;
    }
    let mut values = HashMap::<&str, Vec<&std::ffi::OsStr>>::new();
    let mut flags = Vec::<&str>::new();
    let mut index = usize::from(
        command
            .first()
            .and_then(|arg| arg.to_str())
            .is_some_and(|arg| !arg.starts_with("--")),
    );
    while index < command.len() {
        let Some(flag) = command[index].to_str() else {
            return false;
        };
        match flag {
            "--community-mode" => {
                flags.push(flag);
                index += 1;
            }
            "--rpc" | "--p2p-port" | "--data-dir" | "--eth-rpc-port" | "--validator-seed"
            | "--seeds-file" | "--genesis" | "--model" => {
                let Some(value) = command.get(index + 1) else {
                    return false;
                };
                values.entry(flag).or_default().push(value.as_os_str());
                index += 2;
            }
            _ => return false,
        }
    }
    let exactly_one = |flag: &str| values.get(flag).filter(|found| found.len() == 1);
    let canonical_value = |flag: &str| {
        exactly_one(flag).and_then(|found| canonical_process_path(found[0], process_cwd))
    };
    let resources_match = match (values.get("--seeds-file"), values.get("--genesis")) {
        (Some(seeds), Some(genesis)) if seeds.len() == 1 && genesis.len() == 1 => {
            legacy_packaged_resource_matches(
                seeds[0],
                process_cwd,
                &context.seeds_file,
                "testnet-seeds.txt",
            ) && legacy_packaged_resource_matches(
                genesis[0],
                process_cwd,
                &context.genesis_file,
                "genesis.toml",
            )
        }
        _ => false,
    };
    if canonical_value("--data-dir").as_ref() != Some(&context.data_dir)
        || !resources_match
        || exactly_one("--eth-rpc-port").and_then(|v| v[0].to_str()) != Some("0")
        || !exactly_one("--validator-seed")
            .is_some_and(|values| constant_time_legacy_seed_eq(values[0], &context.validator_seed))
    {
        return false;
    }
    let Some(rpc) = exactly_one("--rpc").and_then(|v| v[0].to_str()) else {
        return false;
    };
    let Some(rpc_port) = rpc
        .strip_prefix("127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
    else {
        return false;
    };
    let Some(p2p_port) = exactly_one("--p2p-port")
        .and_then(|v| v[0].to_str())
        .and_then(|port| port.parse::<u16>().ok())
    else {
        return false;
    };
    if !context.allowed_port_pairs.contains(&(rpc_port, p2p_port)) {
        return false;
    }
    let model_matches = match (&context.model_path, exactly_one("--model")) {
        (None, None) => true,
        (Some(expected), Some(found)) => {
            canonical_process_path(found[0], process_cwd)
                == canonical_process_path(expected.as_os_str(), process_cwd)
        }
        _ => false,
    };
    if !model_matches {
        return false;
    }
    flags.sort_unstable();
    let expected_flags = if context.worker_mode {
        vec!["--community-mode"]
    } else {
        Vec::new()
    };
    if flags != expected_flags {
        return false;
    }
    std::fs::symlink_metadata(&context.data_dir)
        .is_ok_and(|metadata| metadata.file_type().is_dir() && !metadata.file_type().is_symlink())
}

pub fn detect_running_legacy_v07_data_dir(
    config: &NodeConfig,
    validator_seed: &Zeroizing<String>,
    resources: &TestnetResources,
) -> anyhow::Result<Option<PathBuf>> {
    let managed_path = managed_binary_path();
    let managed = match managed_path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("cannot canonicalize managed legacy executable"),
    };
    let mut system = sysinfo::System::new();
    refresh_process_command_metadata(&mut system);
    let mut matches = Vec::new();
    for process in system.processes().values() {
        let Some(executable) = process.exe() else {
            continue;
        };
        if executable
            .canonicalize()
            .unwrap_or_else(|_| executable.to_path_buf())
            != managed
        {
            continue;
        }
        let Some(data_value) = unique_command_flag_value(process.cmd(), "--data-dir") else {
            continue;
        };
        let Some(data_dir) = canonical_process_path(data_value, process.cwd()) else {
            continue;
        };
        let context = build_legacy_windows_stop_context(
            config,
            data_dir.clone(),
            validator_seed.clone(),
            resources,
        )?;
        if legacy_windows_command_matches(process.cmd(), process.cwd(), &context) {
            matches.push(data_dir);
        }
    }
    anyhow::ensure!(
        matches.len() <= 1,
        "more than one exact managed v0.7 desktop process is live; refusing ambiguous data migration"
    );
    Ok(matches.pop())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DetachedProcessIdentity {
    pid: sysinfo::Pid,
    start_time: u64,
    executable: PathBuf,
}

struct ManagedDetachedProcess {
    identity: DetachedProcessIdentity,
    #[cfg_attr(not(windows), allow(dead_code))]
    shutdown_control: DesktopShutdownControl,
    #[cfg(windows)]
    handle: WindowsProcessHandle,
}

#[cfg(windows)]
struct WindowsProcessHandle {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WindowsProcessHandle {}
#[cfg(windows)]
unsafe impl Sync for WindowsProcessHandle {}

#[cfg(windows)]
impl WindowsProcessHandle {
    fn open(pid: u32, expected_start_time: u64) -> std::io::Result<Self> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            PROCESS_TERMINATE,
        };
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        if unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0
        {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(handle);
            }
            return Err(std::io::Error::last_os_error());
        }
        let windows_ticks =
            ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
        const WINDOWS_TO_UNIX_EPOCH_SECONDS: u64 = 11_644_473_600;
        let start_time = windows_ticks
            .checked_div(10_000_000)
            .and_then(|seconds| seconds.checked_sub(WINDOWS_TO_UNIX_EPOCH_SECONDS))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "managed Windows process has an invalid creation timestamp",
                )
            })?;
        if start_time != expected_start_time {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(handle);
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "managed Windows PID was recycled while its identity handle was captured",
            ));
        }
        Ok(Self { handle })
    }

    fn is_live(&self) -> std::io::Result<bool> {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        match unsafe { WaitForSingleObject(self.handle, 0) } {
            WAIT_TIMEOUT => Ok(true),
            WAIT_OBJECT_0 => Ok(false),
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    fn exit_code(&self) -> std::io::Result<Option<u32>> {
        use windows_sys::Win32::Foundation::STILL_ACTIVE;
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;
        let mut code = 0u32;
        if unsafe { GetExitCodeProcess(self.handle, &mut code) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok((code != STILL_ACTIVE as u32).then_some(code))
    }

    fn image_path(&self) -> std::io::Result<PathBuf> {
        use std::os::windows::ffi::OsStringExt as _;
        use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;

        let mut buffer = vec![0u16; 32_768];
        let mut length = buffer.len() as u32;
        if unsafe { QueryFullProcessImageNameW(self.handle, 0, buffer.as_mut_ptr(), &mut length) }
            == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        buffer.truncate(length as usize);
        Ok(PathBuf::from(std::ffi::OsString::from_wide(&buffer)))
    }

    fn terminate(&self) -> std::io::Result<()> {
        use windows_sys::Win32::System::Threading::TerminateProcess;
        if unsafe { TerminateProcess(self.handle, 1) } == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsProcessHandle {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

#[cfg(target_os = "linux")]
struct UnixLegacyProcessHandle {
    pidfd: std::fs::File,
}

#[cfg(target_os = "linux")]
impl UnixLegacyProcessHandle {
    fn open(pid: u32, _expected_executable: &Path) -> anyhow::Result<Self> {
        use std::os::fd::FromRawFd as _;

        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) } as i32;
        if fd < 0 {
            return Err(std::io::Error::last_os_error())
                .context("Linux pidfd_open is unavailable for legacy reconciliation");
        }
        Ok(Self {
            pidfd: unsafe { std::fs::File::from_raw_fd(fd) },
        })
    }

    fn signal_term(&self) -> anyhow::Result<()> {
        use std::os::fd::AsRawFd as _;

        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.pidfd.as_raw_fd(),
                libc::SIGTERM,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
                .context("kernel-bound SIGTERM to legacy arc-node failed")
        }
    }

    fn is_live(&self) -> anyhow::Result<bool> {
        use std::os::fd::AsRawFd as _;

        let mut descriptor = libc::pollfd {
            fd: self.pidfd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut descriptor, 1, 0) };
        if result < 0 {
            return Err(std::io::Error::last_os_error()).context("polling legacy pidfd failed");
        }
        Ok(result == 0)
    }
}

#[cfg(target_os = "macos")]
#[repr(C)]
#[derive(Clone, Copy)]
struct MacAuditToken {
    values: [u32; 8],
}

#[cfg(target_os = "macos")]
struct UnixLegacyProcessHandle {
    token: MacAuditToken,
    pidpath: unsafe extern "C" fn(*mut MacAuditToken, *mut std::ffi::c_void, u32) -> i32,
    signal: unsafe extern "C" fn(*mut MacAuditToken, i32) -> i32,
}

#[cfg(target_os = "macos")]
impl UnixLegacyProcessHandle {
    fn symbol<T: Copy>(name: &'static [u8]) -> anyhow::Result<T> {
        anyhow::ensure!(
            name.last() == Some(&0),
            "dynamic symbol name is not terminated"
        );
        let pointer =
            unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr().cast::<libc::c_char>()) };
        anyhow::ensure!(
            !pointer.is_null(),
            "required macOS audit-token process API is unavailable"
        );
        Ok(unsafe { std::mem::transmute_copy::<*mut std::ffi::c_void, T>(&pointer) })
    }

    fn open(pid: u32, expected_executable: &Path) -> anyhow::Result<Self> {
        type MachPort = u32;
        type KernReturn = i32;
        const KERN_SUCCESS: KernReturn = 0;
        const TASK_AUDIT_TOKEN: i32 = 15;
        const TASK_AUDIT_TOKEN_COUNT: u32 = 8;

        unsafe extern "C" {
            static mach_task_self_: MachPort;
            fn task_name_for_pid(
                target_task: MachPort,
                pid: libc::c_int,
                task_name: *mut MachPort,
            ) -> KernReturn;
            fn task_info(
                target_task: MachPort,
                flavor: i32,
                task_info: *mut i32,
                task_info_count: *mut u32,
            ) -> KernReturn;
            fn mach_port_deallocate(task: MachPort, name: MachPort) -> KernReturn;
        }

        let self_task = unsafe { mach_task_self_ };
        let mut name = 0;
        let status = unsafe { task_name_for_pid(self_task, pid as i32, &mut name) };
        anyhow::ensure!(
            status == KERN_SUCCESS && name != 0,
            "cannot retain a macOS task-name port for legacy pid {pid}"
        );
        let mut token = MacAuditToken { values: [0; 8] };
        let mut count = TASK_AUDIT_TOKEN_COUNT;
        let status = unsafe {
            task_info(
                name,
                TASK_AUDIT_TOKEN,
                token.values.as_mut_ptr().cast::<i32>(),
                &mut count,
            )
        };
        let _ = unsafe { mach_port_deallocate(self_task, name) };
        anyhow::ensure!(
            status == KERN_SUCCESS && count == TASK_AUDIT_TOKEN_COUNT,
            "cannot obtain a macOS audit token for legacy pid {pid}"
        );
        let pidpath = Self::symbol::<
            unsafe extern "C" fn(*mut MacAuditToken, *mut std::ffi::c_void, u32) -> i32,
        >(b"proc_pidpath_audittoken\0")?;
        let signal = Self::symbol::<unsafe extern "C" fn(*mut MacAuditToken, i32) -> i32>(
            b"proc_signal_with_audittoken\0",
        )?;
        let handle = Self {
            token,
            pidpath,
            signal,
        };
        let actual = handle.image_path()?;
        let actual = actual.canonicalize().unwrap_or(actual);
        anyhow::ensure!(
            actual == expected_executable,
            "macOS audit token names a different legacy executable"
        );
        Ok(handle)
    }

    fn image_path(&self) -> anyhow::Result<PathBuf> {
        use std::os::unix::ffi::OsStringExt as _;

        let mut token = self.token;
        let mut buffer = vec![0u8; 4096];
        let length = unsafe {
            (self.pidpath)(
                &mut token,
                buffer.as_mut_ptr().cast::<std::ffi::c_void>(),
                buffer.len() as u32,
            )
        };
        if length <= 0 {
            return Err(std::io::Error::last_os_error())
                .context("macOS audit-token process path is unavailable");
        }
        buffer.truncate(length as usize);
        if buffer.last() == Some(&0) {
            buffer.pop();
        }
        Ok(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
    }

    fn signal_term(&self) -> anyhow::Result<()> {
        let mut token = self.token;
        let result = unsafe { (self.signal)(&mut token, libc::SIGTERM) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
                .context("audit-token-bound SIGTERM to legacy arc-node failed")
        }
    }

    fn is_live(&self) -> anyhow::Result<bool> {
        match self.image_path() {
            Ok(_) => Ok(true),
            Err(error) => {
                let gone = error
                    .chain()
                    .filter_map(|cause| cause.downcast_ref::<std::io::Error>())
                    .any(|cause| {
                        cause.raw_os_error().is_some_and(|code| {
                            code == libc::ESRCH || code == libc::ENOENT || code == libc::EINVAL
                        })
                    });
                if gone {
                    Ok(false)
                } else {
                    Err(error)
                }
            }
        }
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
struct UnixLegacyProcessHandle;

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
impl UnixLegacyProcessHandle {
    fn open(_pid: u32, _expected_executable: &Path) -> anyhow::Result<Self> {
        anyhow::bail!("this Unix platform has no supported kernel-bound legacy process handle")
    }

    fn signal_term(&self) -> anyhow::Result<()> {
        anyhow::bail!("this Unix platform has no supported kernel-bound legacy signal API")
    }

    fn is_live(&self) -> anyhow::Result<bool> {
        anyhow::bail!("this Unix platform has no supported kernel-bound legacy liveness API")
    }
}

async fn stop_detached_arc_node(
    legacy_context: Option<&LegacyWindowsStopContext>,
    expected_data_dir: Option<&Path>,
) -> anyhow::Result<StopSummary> {
    let mut sys = sysinfo::System::new();
    refresh_process_command_metadata(&mut sys);
    let mut targeted = Vec::<ManagedDetachedProcess>::new();
    for proc_ in sys.processes().values() {
        let Some(expected_data_dir) = expected_data_dir else {
            continue;
        };
        let token_flag = std::ffi::OsStr::new("--desktop-shutdown-token-file");
        if !proc_.cmd().iter().any(|argument| argument == token_flag) {
            continue;
        }
        let Some(exe) = proc_.exe() else { continue };
        let exe_canon = exe.canonicalize().unwrap_or(exe.to_path_buf());
        let mut shutdown_control = match desktop_shutdown_control_from_command(proc_.cmd()) {
            Ok(Some(control)) if control.data_dir == expected_data_dir => control,
            Ok(Some(_)) => continue,
            Ok(None) => continue,
            Err(error) => {
                let data_targets_expected = unique_command_flag_value(proc_.cmd(), "--data-dir")
                    .and_then(|value| canonical_process_path(value, proc_.cwd()))
                    .as_deref()
                    == Some(expected_data_dir);
                let token_targets_expected = proc_
                    .cmd()
                    .windows(2)
                    .filter(|pair| pair[0] == token_flag)
                    .any(|pair| {
                        let token = Path::new(&pair[1]);
                        token.file_name()
                            == Some(std::ffi::OsStr::new(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME))
                            && token
                                .parent()
                                .and_then(Path::parent)
                                .and_then(|parent| parent.canonicalize().ok())
                                .as_deref()
                                == Some(expected_data_dir)
                    });
                if !data_targets_expected && !token_targets_expected {
                    continue;
                }
                return Err(error).with_context(|| {
                    format!(
                        "managed detached arc-node pid {} advertises an unrecoverable desktop shutdown capability; refusing to cross the update boundary",
                        proc_.pid()
                    )
                });
            }
        };
        let genesis_arg = unique_command_flag_value(proc_.cmd(), "--genesis").ok_or_else(|| {
            anyhow::anyhow!(
                "managed detached arc-node pid {} does not advertise exactly one genesis file",
                proc_.pid()
            )
        })?;
        let genesis = canonical_process_path(genesis_arg, proc_.cwd()).ok_or_else(|| {
            anyhow::anyhow!(
                "managed detached arc-node pid {} has an unreadable genesis path",
                proc_.pid()
            )
        })?;
        shutdown_control
            .bind_receipt_identity(&exe_canon, &genesis)
            .with_context(|| {
                format!(
                    "managed detached arc-node pid {} has an invalid inherited shutdown receipt",
                    proc_.pid()
                )
            })?;
        let identity = DetachedProcessIdentity {
            pid: proc_.pid(),
            start_time: proc_.start_time(),
            executable: exe_canon,
        };
        #[cfg(windows)]
        let handle = WindowsProcessHandle::open(proc_.pid().as_u32(), proc_.start_time())
            .with_context(|| {
                format!(
                    "failed to retain exact identity handle for managed detached arc-node pid {}",
                    proc_.pid()
                )
            })?;
        #[cfg(windows)]
        ensure_windows_process_image(&handle, &identity)?;
        #[cfg(windows)]
        {
            let mut refreshed = sysinfo::System::new();
            refresh_process_command_metadata(&mut refreshed);
            let process = refreshed
                .process(identity.pid)
                .filter(|process| process_matches_identity(process, &identity))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "managed detached process identity changed while retaining pid {}",
                        identity.pid
                    )
                })?;
            let mut fresh_control = desktop_shutdown_control_from_command(process.cmd())?
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "managed detached process pid {} lost its shutdown capability",
                        identity.pid
                    )
                })?;
            let fresh_genesis_arg = unique_command_flag_value(process.cmd(), "--genesis")
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "managed detached process pid {} lost its exact genesis argument",
                        identity.pid
                    )
                })?;
            let fresh_genesis = canonical_process_path(fresh_genesis_arg, process.cwd())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "managed detached process pid {} has an unreadable refreshed genesis path",
                        identity.pid
                    )
                })?;
            fresh_control.bind_receipt_identity(&identity.executable, &fresh_genesis)?;
            anyhow::ensure!(
                same_desktop_shutdown_control(&shutdown_control, &fresh_control)?,
                "managed detached process capability changed while retaining pid {}",
                identity.pid
            );
            ensure_windows_process_image(&handle, &identity)?;
        }
        targeted.push(ManagedDetachedProcess {
            identity,
            shutdown_control,
            #[cfg(windows)]
            handle,
        });
    }
    if targeted.is_empty() {
        if let Some(context) = legacy_context {
            return stop_one_proven_legacy_node(context).await;
        }
        return Ok(StopSummary::default());
    }

    for target in &mut targeted {
        target
            .shutdown_control
            .ensure_receipt_armed()
            .with_context(|| {
                format!(
                    "failed to arm durable shutdown receipt for managed detached arc-node pid {}",
                    target.identity.pid
                )
            })?;
    }
    let mut gone_unproven = Vec::<usize>::new();
    for (index, target) in targeted.iter().enumerate() {
        if let Err(error) =
            write_desktop_shutdown_request(&target.shutdown_control, target.identity.pid.as_u32())
        {
            match recorded_node_state(target) {
                RecordedNodeState::Gone => {}
                RecordedNodeState::DataDirectoryHeld => {
                    return Err(error.context(data_directory_still_held(target)));
                }
                RecordedNodeState::LiveAndOurs | RecordedNodeState::Unproven => {
                    return Err(error.context(format!(
                        "failed to deliver authenticated graceful stop to managed detached arc-node pid {}; refusing force fallback",
                        target.identity.pid
                    )));
                }
            }
            tracing::warn!(
                pid = %target.identity.pid,
                "managed detached arc-node exited before its authenticated stop request could be delivered; nothing is left to stop and its receipt stays armed for recovery"
            );
            gone_unproven.push(index);
        }
    }

    let still_targeted = wait_for_managed_processes(&targeted, GRACEFUL_STOP_TIMEOUT).await?;
    for (index, target) in targeted.iter().enumerate() {
        if still_targeted.contains(&index) || gone_unproven.contains(&index) {
            continue;
        }
        #[cfg(windows)]
        let exit_code = target.handle.exit_code()?.ok_or_else(|| {
            anyhow::anyhow!(
                "managed detached arc-node pid {} remained live after its wait completed",
                target.identity.pid
            )
        })?;
        #[cfg(windows)]
        let exited_cleanly = exit_code == 0;
        #[cfg(not(windows))]
        let exited_cleanly = true;
        if exited_cleanly && target.shutdown_control.validate_clean_ack()? {
            target.shutdown_control.consume_clean_ack()?;
            continue;
        }
        match recorded_node_state(target) {
            RecordedNodeState::Gone => {}
            RecordedNodeState::DataDirectoryHeld => {
                return Err(anyhow::Error::msg(data_directory_still_held(target)));
            }
            RecordedNodeState::LiveAndOurs | RecordedNodeState::Unproven => {
                #[cfg(windows)]
                anyhow::ensure!(
                    exited_cleanly,
                    "managed detached arc-node pid {} exited with code {exit_code}; final WAL durability was not proven",
                    target.identity.pid
                );
                anyhow::bail!(
                    "managed detached arc-node pid {} exited without publishing its authenticated clean shutdown ACK",
                    target.identity.pid
                );
            }
        }
        tracing::warn!(
            pid = %target.identity.pid,
            "managed detached arc-node exited without proving its final WAL barrier; nothing is left to stop and its receipt stays armed for recovery"
        );
        gone_unproven.push(index);
    }
    #[cfg(unix)]
    if let Some(index) = still_targeted.first() {
        anyhow::bail!(
            "managed detached arc-node pid {} exceeded the graceful shutdown budget; Unix exposes no retained child exit status/kernel handle here, so refusing a numeric-PID force fallback and keeping its receipt armed",
            targeted[*index].identity.pid
        );
    }
    #[cfg(windows)]
    for index in &still_targeted {
        let target = &targeted[*index];
        ensure_windows_process_image(&target.handle, &target.identity)?;
        target.handle.terminate().with_context(|| {
                format!(
                    "operating system refused the retained-handle force fallback for detached arc-node pid {}",
                    target.identity.pid
                )
            })?;
    }

    let remaining =
        wait_for_managed_process_indices(&targeted, &still_targeted, FORCE_STOP_TIMEOUT).await?;
    if !remaining.is_empty() {
        anyhow::bail!(
            "timed out waiting for force-stopped detached arc-node process(es) {} to exit",
            remaining
                .iter()
                .map(|index| targeted[*index].identity.pid.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !still_targeted.is_empty() {
        anyhow::bail!(
            "{} managed detached arc-node process(es) required force termination; their unproven receipts remain armed and the updater boundary is blocked",
            still_targeted.len()
        );
    }

    let summary = StopSummary {
        stopped: targeted.len() - gone_unproven.len(),
        forced: still_targeted.len(),
        gone_unproven: gone_unproven.len(),
    };
    let mut summary = summary;
    if let Some(context) = legacy_context {
        let legacy = stop_one_proven_legacy_node(context).await?;
        summary.stopped += legacy.stopped;
        summary.forced += legacy.forced;
        summary.gone_unproven += legacy.gone_unproven;
    }
    Ok(summary)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecordedNodeState {
    LiveAndOurs,
    Gone,
    Unproven,
    DataDirectoryHeld,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedProcess {
    start_time: u64,
    executable: Option<PathBuf>,
}

fn classify_recorded_node(
    identity: &DetachedProcessIdentity,
    observed: Option<&ObservedProcess>,
) -> RecordedNodeState {
    let Some(observed) = observed else {
        return RecordedNodeState::Gone;
    };
    if observed.start_time != identity.start_time {
        return RecordedNodeState::Gone;
    }
    match observed.executable.as_deref() {
        Some(executable) if executable == identity.executable => RecordedNodeState::LiveAndOurs,
        Some(_) => RecordedNodeState::Gone,
        None => RecordedNodeState::Unproven,
    }
}

#[cfg_attr(windows, allow(dead_code))]
fn observe_recorded_node(identity: &DetachedProcessIdentity) -> RecordedNodeState {
    let mut system = sysinfo::System::new();
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[identity.pid]),
        true,
        sysinfo::ProcessRefreshKind::new().with_exe(sysinfo::UpdateKind::OnlyIfNotSet),
    );
    let observed = system.process(identity.pid).map(|process| ObservedProcess {
        start_time: process.start_time(),
        executable: process
            .exe()
            .map(|exe| exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf())),
    });
    classify_recorded_node(identity, observed.as_ref())
}

fn recorded_node_state(target: &ManagedDetachedProcess) -> RecordedNodeState {
    match recorded_process_state(target) {
        RecordedNodeState::Gone => {
            match node_data_directory_held(&target.shutdown_control.data_dir) {
                Ok(false) => RecordedNodeState::Gone,
                Ok(true) => RecordedNodeState::DataDirectoryHeld,
                Err(_) => RecordedNodeState::Unproven,
            }
        }
        state => state,
    }
}

#[cfg(windows)]
fn recorded_process_state(target: &ManagedDetachedProcess) -> RecordedNodeState {
    match target.handle.is_live() {
        Ok(true) => RecordedNodeState::LiveAndOurs,
        Ok(false) => RecordedNodeState::Gone,
        Err(_) => RecordedNodeState::Unproven,
    }
}

#[cfg(not(windows))]
fn recorded_process_state(target: &ManagedDetachedProcess) -> RecordedNodeState {
    observe_recorded_node(&target.identity)
}

pub(crate) fn node_data_directory_held(data_dir: &Path) -> std::io::Result<bool> {
    let node_lock_path = data_dir.join(".arc-node.lock");
    let node_lock =
        match arc_crypto::secret_file::open_owned_private_read_write_repairing(&node_lock_path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
    match node_lock.try_lock_exclusive() {
        Ok(()) => {
            fs2::FileExt::unlock(&node_lock)?;
            Ok(false)
        }
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn data_directory_still_held(target: &ManagedDetachedProcess) -> String {
    format!(
        "a node still holds the data directory {}, although managed detached arc-node pid {} no longer matches its recorded launch identity; refusing to treat it as exited or to start a recovery node beside it",
        paths::display_with_home_redacted(&target.shutdown_control.data_dir),
        target.identity.pid
    )
}

#[cfg(windows)]
async fn stop_one_proven_legacy_node(
    context: &LegacyWindowsStopContext,
) -> anyhow::Result<StopSummary> {
    let managed_path = managed_binary_path();
    let managed = match managed_path.canonicalize() {
        Ok(managed) => managed,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StopSummary::default());
        }
        Err(error) => {
            return Err(error)
                .context("cannot canonicalize the legacy managed arc-node executable");
        }
    };
    if binary_supports_flag(&managed, "--desktop-shutdown-token-file") {
        return Ok(StopSummary::default());
    }
    let mut system = sysinfo::System::new();
    refresh_process_command_metadata(&mut system);
    let matches = system
        .processes()
        .values()
        .filter(|process| {
            process
                .exe()
                .map(|exe| exe.canonicalize().unwrap_or(exe.to_path_buf()) == managed)
                .unwrap_or(false)
                && legacy_windows_command_matches(process.cmd(), process.cwd(), context)
        })
        .map(|process| DetachedProcessIdentity {
            pid: process.pid(),
            start_time: process.start_time(),
            executable: managed.clone(),
        })
        .collect::<Vec<_>>();
    if matches.is_empty() {
        return Ok(StopSummary::default());
    }
    anyhow::ensure!(
        matches.len() == 1,
        "refusing tokenless legacy migration because more than one exact desktop argv match is live"
    );
    let identity = &matches[0];
    let handle = WindowsProcessHandle::open(identity.pid.as_u32(), identity.start_time)
        .context("failed to retain the one-time legacy migration process handle")?;
    ensure_windows_process_image(&handle, identity)?;

    let mut refreshed = sysinfo::System::new();
    refresh_process_command_metadata(&mut refreshed);
    refreshed
        .process(identity.pid)
        .filter(|process| process_matches_identity(process, identity))
        .filter(|process| legacy_windows_command_matches(process.cmd(), process.cwd(), context))
        .ok_or_else(|| {
            anyhow::anyhow!("legacy managed process identity changed during migration proof")
        })?;
    ensure_windows_process_image(&handle, identity)?;
    tracing::warn!(
        pid = identity.pid.as_u32(),
        data_dir = %context.data_dir.display(),
        "LEGACY MIGRATION RECEIPT: force-stopping one exact tokenless pre-v0.8 desktop node; no graceful channel exists, chain data is preserved, and this is not a clean shutdown"
    );
    handle
        .terminate()
        .context("one-time legacy retained-handle termination failed")?;
    let deadline = Instant::now() + FORCE_STOP_TIMEOUT;
    while handle.is_live()? {
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out reaping the one-time legacy Windows node"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(StopSummary {
        stopped: 1,
        forced: 1,
        gone_unproven: 0,
    })
}

#[cfg(unix)]
fn legacy_rpc_port(command: &[std::ffi::OsString]) -> Option<u16> {
    unique_command_flag_value(command, "--rpc")?
        .to_str()?
        .strip_prefix("127.0.0.1:")?
        .parse()
        .ok()
}

#[cfg(unix)]
async fn wait_for_legacy_v07_shutdown_readiness(rpc_port: u16) -> anyhow::Result<()> {
    const LEGACY_READINESS_TIMEOUT: Duration = Duration::from_secs(300);
    const LEGACY_VERSIONS: [&str; 3] = ["0.7.7", "0.7.10", "0.7.11"];

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let url = format!("http://127.0.0.1:{rpc_port}/health");
    let deadline = Instant::now() + LEGACY_READINESS_TIMEOUT;
    loop {
        if let Ok(response) = client.get(&url).send().await {
            if response.status().is_success() {
                if let Ok(body) = response.json::<serde_json::Value>().await {
                    if legacy_v07_health_ready(&body, &LEGACY_VERSIONS)? {
                        return Ok(());
                    }
                }
            }
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "exact legacy arc-node never reached v0.7 readiness; its SIGTERM WAL handler may not be installed, so manual recovery is required"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[cfg(unix)]
fn legacy_v07_health_ready(
    body: &serde_json::Value,
    allowed_versions: &[&str],
) -> anyhow::Result<bool> {
    let version = body.get("version").and_then(serde_json::Value::as_str);
    let status = body.get("status").and_then(serde_json::Value::as_str);
    if status == Some("ok") && version.is_some_and(|value| allowed_versions.contains(&value)) {
        return Ok(true);
    }
    if let Some(version) = version {
        anyhow::bail!(
            "legacy argv matched but loopback health reports unexpected version {version}; refusing to signal"
        );
    }
    Ok(false)
}

#[cfg(unix)]
async fn stop_one_proven_legacy_node(
    context: &LegacyWindowsStopContext,
) -> anyhow::Result<StopSummary> {
    let managed_path = managed_binary_path();
    let managed = match managed_path.canonicalize() {
        Ok(managed) => managed,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StopSummary::default());
        }
        Err(error) => {
            return Err(error).context("cannot canonicalize legacy managed arc-node executable");
        }
    };
    let mut system = sysinfo::System::new();
    refresh_process_command_metadata(&mut system);
    let matches = system
        .processes()
        .values()
        .filter_map(|process| {
            let executable = process.exe()?;
            let executable = executable
                .canonicalize()
                .unwrap_or_else(|_| executable.to_path_buf());
            (executable == managed
                && legacy_windows_command_matches(process.cmd(), process.cwd(), context))
            .then(|| {
                Some((
                    DetachedProcessIdentity {
                        pid: process.pid(),
                        start_time: process.start_time(),
                        executable,
                    },
                    legacy_rpc_port(process.cmd())?,
                ))
            })?
        })
        .collect::<Vec<_>>();
    if matches.is_empty() {
        return Ok(StopSummary::default());
    }
    anyhow::ensure!(
        matches.len() == 1,
        "refusing tokenless legacy migration because more than one exact desktop argv match is live"
    );
    let (identity, rpc_port) = &matches[0];
    let handle = UnixLegacyProcessHandle::open(identity.pid.as_u32(), &identity.executable)
        .context("failed to retain kernel-bound identity for the legacy desktop node")?;

    let mut refreshed = sysinfo::System::new();
    refresh_process_command_metadata(&mut refreshed);
    refreshed
        .process(identity.pid)
        .filter(|process| process_matches_identity(process, identity))
        .filter(|process| legacy_windows_command_matches(process.cmd(), process.cwd(), context))
        .ok_or_else(|| {
            anyhow::anyhow!("legacy managed process identity changed during retained proof")
        })?;

    wait_for_legacy_v07_shutdown_readiness(*rpc_port).await?;
    anyhow::ensure!(
        handle.is_live()?,
        "legacy node exited before the token-bound graceful signal"
    );
    tracing::warn!(
        pid = identity.pid.as_u32(),
        data_dir = %context.data_dir.display(),
        "LEGACY MIGRATION RECEIPT: sending kernel-identity-bound SIGTERM to one exact ready v0.7 desktop node; preserved legacy data will not be replayed by v0.8"
    );
    handle.signal_term()?;
    let deadline = Instant::now() + GRACEFUL_STOP_TIMEOUT;
    while handle.is_live()? {
        anyhow::ensure!(
            Instant::now() < deadline,
            "timed out waiting for exact legacy v0.7 node to finish its WAL handler; refusing numeric-PID force fallback"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(StopSummary {
        stopped: 1,
        forced: 0,
        gone_unproven: 0,
    })
}

#[cfg(windows)]
fn ensure_windows_process_image(
    handle: &WindowsProcessHandle,
    identity: &DetachedProcessIdentity,
) -> anyhow::Result<()> {
    let image = handle
        .image_path()
        .context("failed to query retained Windows process image")?;
    let image = image.canonicalize().unwrap_or(image);
    anyhow::ensure!(
        image == identity.executable,
        "retained Windows process image changed from the exact managed executable"
    );
    Ok(())
}

fn process_matches_identity(
    process: &sysinfo::Process,
    identity: &DetachedProcessIdentity,
) -> bool {
    process.start_time() == identity.start_time
        && process
            .exe()
            .map(|exe| exe.canonicalize().unwrap_or(exe.to_path_buf()) == identity.executable)
            .unwrap_or(false)
}

async fn wait_for_managed_processes(
    processes: &[ManagedDetachedProcess],
    timeout: Duration,
) -> anyhow::Result<Vec<usize>> {
    wait_for_managed_process_indices(
        processes,
        &(0..processes.len()).collect::<Vec<_>>(),
        timeout,
    )
    .await
}

async fn wait_for_managed_process_indices(
    processes: &[ManagedDetachedProcess],
    indices: &[usize],
    timeout: Duration,
) -> anyhow::Result<Vec<usize>> {
    let deadline = Instant::now() + timeout;
    loop {
        #[cfg(unix)]
        let mut refreshed = sysinfo::System::new();
        #[cfg(unix)]
        refreshed.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        let mut live = Vec::new();
        for index in indices {
            let target = &processes[*index];
            #[cfg(unix)]
            let is_live = refreshed
                .process(target.identity.pid)
                .map(|process| process_matches_identity(process, &target.identity))
                .unwrap_or(false);
            #[cfg(windows)]
            let is_live = target.handle.is_live().with_context(|| {
                format!(
                    "failed to inspect retained process handle for detached arc-node pid {}",
                    target.identity.pid
                )
            })?;
            if is_live {
                live.push(*index);
            }
        }
        if live.is_empty() || Instant::now() >= deadline {
            return Ok(live);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub fn managed_binary_path() -> PathBuf {
    paths::arc_home().join("bin").join(if cfg!(windows) {
        "arc-node.exe"
    } else {
        "arc-node"
    })
}

fn which_on_path(name: &str) -> anyhow::Result<PathBuf> {
    let path = std::env::var_os("PATH").ok_or_else(|| anyhow::anyhow!("no PATH"))?;
    let exe = if cfg!(windows) {
        format!("{}.exe", name)
    } else {
        name.into()
    };
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(&exe);
        if cand.is_file() {
            return Ok(cand);
        }
    }
    Err(anyhow::anyhow!("{} not found on PATH", name))
}

pub fn resolve_data_dir(s: &str) -> PathBuf {
    paths::expand_tilde(s)
}

pub fn managed_shutdown_recovery_required(configured_data_dir: &str) -> anyhow::Result<bool> {
    let data_dir = resolve_data_dir(configured_data_dir);
    if !data_dir.exists() {
        return Ok(false);
    }
    arc_crypto::secret_file::desktop_shutdown_lifecycle_state(&data_dir)
        .map(|state| !state.is_clear())
        .with_context(|| {
            format!(
                "cannot inspect managed-node durability receipt/ACK under {}",
                data_dir.display()
            )
        })
}

fn tcp_available(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    TcpListener::bind(addr).is_ok()
}

fn udp_available(port: u16) -> bool {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    UdpSocket::bind(addr).is_ok()
}

fn choose_port_pair_with_probes(
    preferred_rpc: u16,
    preferred_p2p: u16,
    mut rpc_available: impl FnMut(u16) -> bool,
    mut p2p_available: impl FnMut(u16) -> bool,
) -> anyhow::Result<(u16, u16)> {
    for i in 0..5 {
        let rpc = preferred_rpc.saturating_add(i * 10);
        let p2p = preferred_p2p.saturating_add(i * 10);
        if rpc_available(rpc) && p2p_available(p2p) {
            return Ok((rpc, p2p));
        }
    }
    Err(anyhow::anyhow!(
        "RPC ports {}+ (TCP) and P2P ports {}+ (UDP) are all busy across 5 fallbacks. \
         On Windows this is usually a Hyper-V/WSL2 UDP exclusion range - run \
         `netsh int ipv4 show excludedportrange protocol=udp` to check. Change the RPC port in Settings to move both.",
        preferred_rpc,
        preferred_p2p
    ))
}

fn choose_port_pair(preferred_rpc: u16, preferred_p2p: u16) -> anyhow::Result<(u16, u16)> {
    choose_port_pair_with_probes(preferred_rpc, preferred_p2p, tcp_available, udp_available)
}

impl Default for NodeManager {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
fn _path_sanity(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_rpc_port_is_used_before_first_start() {
        let mut manager = NodeManager::new();

        assert_eq!(manager.rpc_port, 9090);
        assert!(manager.configure_rpc_port_if_stopped(19_960));
        assert_eq!(manager.rpc_port, 19_960);
        assert!(!manager.is_running());
    }

    #[test]
    fn crash_restart_policy_is_exponential_and_caps_at_five_restarts() {
        let mut policy = CrashRestartPolicy::default();
        let now = Instant::now();
        let delays = [1, 2, 4, 8, 16];
        for (index, seconds) in delays.into_iter().enumerate() {
            let (attempt, delay) = policy.schedule_after_crash(now).unwrap();
            assert_eq!(attempt, index as u8 + 1);
            assert_eq!(delay, Duration::from_secs(seconds));
            assert!(!policy.consume_due(now));
            assert!(policy.consume_due(now + delay));
        }
        assert!(policy.schedule_after_crash(now).is_none());
        assert_eq!(policy.restarts_attempted, MAX_CRASH_RESTARTS);
        policy.reset();
        assert_eq!(policy.restarts_attempted, 0);
    }

    #[test]
    fn crash_restart_slow_backoff_caps_without_resetting_the_fast_budget() {
        let mut policy = CrashRestartPolicy {
            auto_start_enabled: true,
            ..Default::default()
        };
        let now = Instant::now();
        for _ in 0..MAX_CRASH_RESTARTS {
            policy.schedule_after_crash(now).unwrap();
        }
        for seconds in [600, 1200, 2400, 3600, 3600, 3600] {
            let (_, delay) = policy.schedule_after_crash(now).unwrap();
            assert_eq!(delay.as_secs(), seconds);
            assert!(policy.slow_retry_pending());
            assert!(!policy.is_due(now));
            assert!(policy.consume_due(now + delay));
            assert_eq!(policy.restarts_attempted, MAX_CRASH_RESTARTS);
        }
        policy.reset_after_stable_run(now, now - CRASH_RESTART_STABLE_RUNTIME);
        assert_eq!(policy.schedule_after_crash(now).unwrap().1.as_secs(), 1);
        assert!(policy.auto_start_enabled);
    }

    #[test]
    fn crash_restart_slow_wait_is_cancelled_by_stop_preferences_or_manual_start() {
        for action in 0..3 {
            let mut manager = NodeManager::new();
            manager.desired_running = true;
            manager.crash_restart_policy.auto_start_enabled = true;
            manager.crash_restart_policy.restarts_attempted = MAX_CRASH_RESTARTS;
            manager
                .crash_restart_policy
                .schedule_after_crash(Instant::now());
            assert!(manager.crash_retry_in_secs().is_some());
            match action {
                0 => manager.clear_desired_running(),
                1 => manager.set_crash_autostart_enabled(false),
                _ => manager.cancel_slow_crash_retry(),
            }
            assert!(manager.crash_retry_in_secs().is_none());
            assert!(!manager.desired_running);
            assert!(manager.crash_restart_policy.retry_at.is_none());
            manager.set_crash_autostart_enabled(true);
            assert!(!manager.desired_running);
        }
    }

    #[test]
    fn crash_restart_budget_resets_only_after_ten_stable_minutes() {
        let mut policy = CrashRestartPolicy::default();
        let now = Instant::now();
        policy.schedule_after_crash(now);
        assert!(!policy.reset_after_stable_run(
            now,
            now - CRASH_RESTART_STABLE_RUNTIME + Duration::from_secs(1)
        ));
        assert_eq!(policy.restarts_attempted, 1);
        assert!(policy.reset_after_stable_run(now, now - CRASH_RESTART_STABLE_RUNTIME));
        assert_eq!(policy.restarts_attempted, 0);
    }

    #[cfg(windows)]
    fn private_directory_rebarrier_staging(path: &Path) -> PathBuf {
        path.parent().unwrap().join(format!(
            ".arc-private-directory-namespace-{}.rebarrier",
            arc_crypto::secret_file::namespace_path_digest(path).unwrap()
        ))
    }

    fn resource_test_dir(label: &str) -> PathBuf {
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "arc-desktop-network-resource-{label}-{}-{}",
            std::process::id(),
            uuid_like()
        ))
    }

    fn receipt_control_for_executable(
        dir: &Path,
        executable: &Path,
    ) -> (DesktopShutdownControl, PathBuf) {
        arc_crypto::secret_file::secure_private_directory_tree(dir).unwrap();
        let genesis = dir.join("receipt-genesis.toml");
        arc_crypto::secret_file::durably_publish_new_private(
            &genesis,
            b"[chain]\nname='desktop-stop-test'\n",
        )
        .unwrap();
        let mut control = prepare_desktop_shutdown_control(dir).unwrap();
        control.arm_receipt(executable, &genesis).unwrap();
        (control, genesis)
    }

    #[test]
    fn receipt_bound_executable_identity_survives_new_gui_environment_resolution() {
        let dir = resource_test_dir("persisted-executable");
        arc_crypto::secret_file::secure_private_directory_tree(&dir).unwrap();
        let _control = prepare_desktop_shutdown_control(&dir).unwrap();
        let original = std::env::current_exe().unwrap().canonicalize().unwrap();
        let persisted = persist_managed_executable_identity(&dir, &original).unwrap();
        assert_eq!(persisted, original);

        let recovered = load_managed_executable_identity(&dir).unwrap();
        assert_eq!(recovered, original);

        let identity = managed_executable_identity_file(&dir);
        arc_crypto::secret_file::durably_replace_private(
            &identity,
            b"arc.desktop.executable-path.v1\npath_utf8_hex=zz\n",
        )
        .unwrap();
        assert!(load_managed_executable_identity(&dir).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn testnet_resources_are_required_regular_bundle_files() {
        let dir = resource_test_dir("regular");
        std::fs::create_dir_all(&dir).unwrap();
        let seeds = dir.join("testnet-seeds.txt");
        let genesis = dir.join("genesis.toml");
        std::fs::write(&seeds, "127.0.0.1:9000\n").unwrap();
        std::fs::write(&genesis, "chain_id = \"arc-testnet\"\n").unwrap();

        let resources = TestnetResources {
            seeds_file: Some(seeds.clone()),
            genesis_file: Some(genesis.clone()),
        };
        let (validated_seeds, validated_genesis) =
            required_testnet_resources(&resources).expect("regular bundle files are valid");
        assert_eq!(validated_seeds, seeds);
        assert_eq!(validated_genesis, genesis);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_testnet_resource_fails_closed() {
        let dir = resource_test_dir("missing");
        std::fs::create_dir_all(&dir).unwrap();
        let seeds = dir.join("testnet-seeds.txt");
        std::fs::write(&seeds, "127.0.0.1:9000\n").unwrap();
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: None,
        };

        let error = required_testnet_resources(&resources).unwrap_err();
        assert!(error.to_string().contains("genesis.toml is missing"));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stable_network_identity_survives_bundle_mount_path_change_while_fenced() {
        let root = resource_test_dir("stable-appimage-recovery");
        let data = root.join("data-v3");
        let mount_a = root.join(".mount_A/resources");
        let mount_b = root.join(".mount_B/resources");
        std::fs::create_dir_all(&mount_a).unwrap();
        std::fs::create_dir_all(&mount_b).unwrap();
        let lifecycle_lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        let seeds_a = mount_a.join("testnet-seeds.txt");
        let genesis_a = mount_a.join("genesis.toml");
        std::fs::write(&seeds_a, b"seed-A\n").unwrap();
        std::fs::write(&genesis_a, b"[chain]\nname='A'\n").unwrap();
        let first = materialize_stable_testnet_resources(
            &data,
            &TestnetResources {
                seeds_file: Some(seeds_a),
                genesis_file: Some(genesis_a),
            },
            &lifecycle_lock,
        )
        .unwrap();
        let stable_genesis = first.genesis_file.clone().unwrap();
        let old_bytes = std::fs::read(&stable_genesis).unwrap();

        let mut control = prepare_desktop_shutdown_control(&data).unwrap();
        control
            .arm_receipt(&std::env::current_exe().unwrap(), &stable_genesis)
            .unwrap();
        std::fs::remove_dir_all(root.join(".mount_A")).unwrap();
        std::fs::write(mount_b.join("testnet-seeds.txt"), b"seed-B\n").unwrap();
        std::fs::write(mount_b.join("genesis.toml"), b"[chain]\nname='B'\n").unwrap();

        let recovered = materialize_stable_testnet_resources(
            &data,
            &TestnetResources {
                seeds_file: Some(mount_b.join("testnet-seeds.txt")),
                genesis_file: Some(mount_b.join("genesis.toml")),
            },
            &lifecycle_lock,
        )
        .unwrap();
        assert_eq!(recovered.genesis_file.unwrap(), stable_genesis);
        assert_eq!(std::fs::read(stable_genesis).unwrap(), old_bytes);
        drop(lifecycle_lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn own_crash_backoff_and_setup_do_not_report_another_desktop() {
        let mut manager = NodeManager::new();
        manager.desired_running = true;
        let start = manager
            .require_no_pending_crash_recovery()
            .unwrap_err()
            .to_string();
        let setup = manager
            .require_idle_for_binary_check()
            .unwrap_err()
            .to_string();
        assert!(start.contains("recovering your node"));
        assert!(setup.contains("Stop the node"));
        assert!(!start.contains("already open"));
        assert!(!setup.contains("already open"));
        manager.desired_running = false;
        assert!(manager.require_no_pending_crash_recovery().is_ok());
        assert!(manager.require_idle_for_binary_check().is_ok());
    }

    #[test]
    fn existing_owner_probe_never_changes_directory_contents() {
        fn snapshot(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
            fn walk(
                root: &Path,
                at: &Path,
                out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>,
            ) {
                for entry in std::fs::read_dir(at).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        out.insert(path.strip_prefix(root).unwrap().to_owned(), Vec::new());
                        walk(root, &path, out);
                    } else {
                        out.insert(
                            path.strip_prefix(root).unwrap().to_owned(),
                            std::fs::read(&path).unwrap(),
                        );
                    }
                }
            }
            let mut out = std::collections::BTreeMap::new();
            walk(root, root, &mut out);
            out
        }
        let root = tempfile::tempdir().unwrap();
        let data = root.path().canonicalize().unwrap().join("data-v3");
        let configured = data.to_string_lossy();
        let before = snapshot(root.path());
        probe_existing_managed_lifecycle_owner(&configured).unwrap();
        assert_eq!(snapshot(root.path()), before);
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("sentinel"), b"unchanged").unwrap();
        let before = snapshot(root.path());
        probe_existing_managed_lifecycle_owner(&configured).unwrap();
        assert_eq!(snapshot(root.path()), before);
        let owner = acquire_managed_lifecycle_lock(&configured).unwrap();
        drop(owner);
        let before = snapshot(root.path());
        probe_existing_managed_lifecycle_owner(&configured).unwrap();
        assert_eq!(snapshot(root.path()), before);
        let owner_path = data
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
        let owner_bytes = std::fs::read(&owner_path).unwrap();
        let owner = arc_crypto::secret_file::open_private_read_write(&owner_path).unwrap();
        owner.try_lock_exclusive().unwrap();
        let error = probe_existing_managed_lifecycle_owner(&configured).unwrap_err();
        assert!(error.downcast_ref::<ManagedLifecycleContention>().is_some());
        fs2::FileExt::unlock(&owner).unwrap();
        assert_eq!(std::fs::read(owner_path).unwrap(), owner_bytes);
        assert_eq!(snapshot(root.path()), before);
    }

    #[test]
    fn managed_lifecycle_lock_serializes_desktop_processes() {
        let root = resource_test_dir("lifecycle-lock");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let configured = root.join("data-v3").to_string_lossy().into_owned();
        let first = acquire_managed_lifecycle_lock(&configured).unwrap();
        let first_nonce = *first.session_nonce().unwrap();
        let error = match acquire_managed_lifecycle_lock(&configured) {
            Ok(_) => panic!("a second desktop must not acquire the managed lifecycle"),
            Err(error) => error,
        };
        assert!(
            error.downcast_ref::<ManagedLifecycleContention>().is_some(),
            "{error}"
        );
        assert_eq!(error.to_string(), crate::start_fence::ALREADY_OPEN);
        assert!(!error.to_string().contains(&configured));
        let denied =
            lifecycle_lock_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(denied
            .downcast_ref::<ManagedLifecycleContention>()
            .is_none());
        drop(first);
        let second = acquire_managed_lifecycle_lock(&configured).unwrap();
        assert_ne!(first_nonce, *second.session_nonce().unwrap());
        let data = PathBuf::from(&configured);
        assert!(
            !has_exact_lifecycle_namespace_proof(&data, &first_nonce).unwrap(),
            "a completed prior desktop session must not authorize a delayed child"
        );
        assert!(
            has_exact_lifecycle_namespace_proof(&data, second.session_nonce().unwrap()).unwrap()
        );
        drop(second);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn provisional_orphan_lease_cannot_launch_and_prepares_after_node_lock_reaps() {
        let root = resource_test_dir("lifecycle-orphan-transition");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let data = root.join("data-v3");
        drop(acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap());

        let node_lock_path = data.join(".arc-node.lock");
        arc_crypto::secret_file::durably_publish_new_private(
            &node_lock_path,
            b"schema=arc.node.data-lock.v1\npid=1\n",
        )
        .unwrap();
        let node_lock = arc_crypto::secret_file::open_private_read_write(&node_lock_path).unwrap();
        node_lock.try_lock_exclusive().unwrap();

        let provisional =
            acquire_managed_lifecycle_lock_for_reconciliation(&data.to_string_lossy()).unwrap();
        let error = provisional
            .ensure_data_dir(&data.canonicalize().unwrap())
            .expect_err("a provisional orphan lease must not authorize launch or mutation");
        assert!(error.to_string().contains("durability barrier"));
        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);

        let prepared = refresh_managed_lifecycle_namespace(provisional).unwrap();
        prepared
            .ensure_data_dir(&data.canonicalize().unwrap())
            .unwrap();
        drop(prepared);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_lifecycle_lock_migrates_v1_proof_and_lock_residue() {
        let root = resource_test_dir("lifecycle-lock-v1-proof-residue");
        let data = root.join("data-v3");
        let control = data.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        arc_crypto::secret_file::secure_private_directory_tree(&control).unwrap();
        let retired_v1_proof = control.join("lifecycle.namespace-proof");
        arc_crypto::secret_file::durably_publish_new_private(
            &retired_v1_proof,
            b"arc.desktop.lifecycle-namespace.v1\n",
        )
        .unwrap();
        arc_crypto::secret_file::durably_publish_new_private(
            &control.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME),
            b"arc.desktop.lifecycle-lock.v1\n",
        )
        .unwrap();

        let lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        assert!(has_exact_lifecycle_namespace_proof(&data, lock.session_nonce().unwrap()).unwrap());
        assert_eq!(
            std::fs::read(&retired_v1_proof).unwrap(),
            b"arc.desktop.lifecycle-namespace.retired-by-v3\n"
        );

        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn managed_lifecycle_lock_rejects_invalid_namespace_proof() {
        let root = resource_test_dir("lifecycle-lock-invalid-proof");
        let data = root.join("data-v3");
        let control = data.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        arc_crypto::secret_file::secure_private_directory_tree(&control).unwrap();
        let proof_path =
            arc_crypto::secret_file::desktop_lifecycle_namespace_proof_path(&data).unwrap();
        arc_crypto::secret_file::durably_publish_new_private(
            &proof_path,
            b"arc.desktop.lifecycle-namespace.v3\n",
        )
        .unwrap();

        let error = match acquire_managed_lifecycle_lock(&data.to_string_lossy()) {
            Ok(_) => panic!("an invalid namespace proof must fail closed"),
            Err(error) => error,
        };
        let error_chain = format!("{error:#}");
        assert!(
            error_chain.contains("namespace proof has invalid contents"),
            "unexpected error: {error_chain}"
        );
        assert!(!control.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME).exists());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn first_launch_prepares_only_the_managed_arc_root() {
        let home = resource_test_dir("first-launch-root");
        arc_crypto::secret_file::secure_private_directory_tree(&home).unwrap();
        let managed_root = home.join(".arc");
        let data = managed_root.join("data-v3");

        let root_guard = prepare_first_launch_managed_root_at(&data, &managed_root)
            .unwrap()
            .expect("first launch must retain the managed-root namespace guard");
        assert!(managed_root.is_dir());
        let lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        assert!(data.is_dir());

        drop(lock);
        drop(root_guard);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn first_launch_rebarriers_a_visible_managed_root_before_creating_its_child() {
        let home = resource_test_dir("first-launch-visible-root-retry");
        arc_crypto::secret_file::secure_private_directory_tree(&home).unwrap();
        let managed_root = home.join(".arc");
        let data = home.join(".ARC").join("DATA-V3");

        arc_crypto::secret_file::secure_private_directory(&managed_root).unwrap();
        let root_guard = prepare_first_launch_managed_root_at(&data, &managed_root)
            .unwrap()
            .expect("visible root without data must re-enter the namespace protocol");
        assert!(arc_crypto::secret_file::same_private_directory_namespace(
            root_guard.target(),
            &managed_root,
        )
        .unwrap());
        assert!(managed_root.is_dir());
        assert!(!private_directory_rebarrier_staging(&managed_root).exists());

        let lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        assert!(data.is_dir());
        drop(lock);
        drop(root_guard);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn custom_data_parent_must_already_exist() {
        let root = resource_test_dir("custom-parent-missing");
        let data = root.join("operator-owned").join("data-v3");

        let error = match acquire_managed_lifecycle_lock(&data.to_string_lossy()) {
            Ok(_) => panic!("custom missing parent must fail closed"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("must already exist"));
        assert!(!root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn custom_symlinked_parent_is_rejected_before_external_sidecar_mutation() {
        use std::os::unix::fs::symlink;

        let root = resource_test_dir("custom-parent-link-no-mutation");
        let outside = root.join("outside");
        arc_crypto::secret_file::secure_private_directory_tree(&outside).unwrap();
        let linked_parent = root.join("operator-owned");
        symlink(&outside, &linked_parent).unwrap();
        let data = linked_parent.join("data-v3");

        let error = match acquire_managed_lifecycle_lock(&data.to_string_lossy()) {
            Ok(_) => panic!("a linked custom parent must fail closed"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("linked/non-directory"),
            "{error}"
        );
        assert!(
            std::fs::read_dir(&outside).unwrap().next().is_none(),
            "validation must not create a namespace-lock sidecar in the symlink target"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn managed_lifecycle_lock_restores_staged_data_directory() {
        let root = resource_test_dir("lifecycle-lock-staged-data");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let data = root.canonicalize().unwrap().join("data-v3");
        let staged = private_directory_rebarrier_staging(&data);
        arc_crypto::secret_file::secure_private_directory_tree(&staged).unwrap();

        let lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        assert!(data.is_dir());
        assert!(!staged.exists());
        assert!(data
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME)
            .is_file());

        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn managed_lifecycle_lock_restores_staged_control_directory() {
        let root = resource_test_dir("lifecycle-lock-staged-control");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let data = data.canonicalize().unwrap();
        let control = data.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        let staged = private_directory_rebarrier_staging(&control);
        arc_crypto::secret_file::secure_private_directory_tree(&staged).unwrap();

        let lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        assert!(control.is_dir());
        assert!(!staged.exists());
        assert!(control.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME).is_file());

        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn managed_lifecycle_lock_accepts_existing_case_variant_namespace() {
        let root = resource_test_dir("lifecycle-lock-case-variant");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let canonical_data = data.canonicalize().unwrap();
        let configured = root.join("DATA-V3");

        let lock = acquire_managed_lifecycle_lock(&configured.to_string_lossy()).unwrap();
        assert_eq!(lock.data_dir, canonical_data);
        assert!(canonical_data
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME)
            .is_file());

        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn stable_network_materialization_restores_staged_directory() {
        let root = resource_test_dir("stable-network-staged-directory");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let data = root.join("data-v3");
        let lifecycle_lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        let data = data.canonicalize().unwrap();
        let network = data.join(DESKTOP_NETWORK_IDENTITY_DIR_NAME);
        let staged = private_directory_rebarrier_staging(&network);
        arc_crypto::secret_file::secure_private_directory_tree(&staged).unwrap();

        let bundle = root.join("bundle");
        std::fs::create_dir_all(&bundle).unwrap();
        let seeds = bundle.join("testnet-seeds.txt");
        let genesis = bundle.join("genesis.toml");
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let stable = materialize_stable_testnet_resources(
            &data,
            &TestnetResources {
                seeds_file: Some(seeds),
                genesis_file: Some(genesis),
            },
            &lifecycle_lock,
        )
        .unwrap();

        assert!(network.is_dir());
        assert!(!staged.exists());
        assert_eq!(
            std::fs::read(stable.seeds_file.unwrap()).unwrap(),
            b"seed.example:9001\n"
        );
        assert_eq!(
            std::fs::read(stable.genesis_file.unwrap()).unwrap(),
            b"[chain]\nname='arc-testnet'\n"
        );

        drop(lifecycle_lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stable_network_materialization_reuses_only_bounded_destination_staging() {
        let root = resource_test_dir("stable-network-bounded-staging");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let data = root.join("data-v3");
        let lifecycle_lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        let data = data.canonicalize().unwrap();
        let network = data.join(DESKTOP_NETWORK_IDENTITY_DIR_NAME);
        arc_crypto::secret_file::secure_private_directory_tree(&network).unwrap();
        let stable_seeds = network.join(DESKTOP_STABLE_SEEDS_FILE_NAME);
        let stable_genesis = network.join(DESKTOP_STABLE_GENESIS_FILE_NAME);
        let seeds_staging = stable_network_replacement_staging(&stable_seeds);
        let genesis_staging = stable_network_replacement_staging(&stable_genesis);
        for staging in [&seeds_staging, &genesis_staging] {
            let mut file = arc_crypto::secret_file::create_new_private(staging).unwrap();
            file.write_all(b"partial crash residue").unwrap();
            file.sync_all().unwrap();
        }
        let unrelated = network.join(".testnet-seeds.txt.operator.replace");
        arc_crypto::secret_file::durably_publish_new_private(&unrelated, b"operator-owned\n")
            .unwrap();

        let bundle = root.join("bundle");
        std::fs::create_dir_all(&bundle).unwrap();
        let seeds = bundle.join("testnet-seeds.txt");
        let genesis = bundle.join("genesis.toml");
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let stable = materialize_stable_testnet_resources(
            &data,
            &TestnetResources {
                seeds_file: Some(seeds),
                genesis_file: Some(genesis),
            },
            &lifecycle_lock,
        )
        .unwrap();

        assert!(!seeds_staging.exists());
        assert!(!genesis_staging.exists());
        assert_eq!(std::fs::read(&unrelated).unwrap(), b"operator-owned\n");
        assert_eq!(
            std::fs::read(stable.seeds_file.unwrap()).unwrap(),
            b"seed.example:9001\n"
        );
        assert_eq!(
            std::fs::read(stable.genesis_file.unwrap()).unwrap(),
            b"[chain]\nname='arc-testnet'\n"
        );

        drop(lifecycle_lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn updater_fence_survives_ipc_window_and_failed_install_abort_releases_it() {
        let root = resource_test_dir("updater-lifecycle-window");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let configured = root.join("data-v3").to_string_lossy().into_owned();
        let mut installer_gui = NodeManager::new();
        installer_gui
            .configure_managed_data_dir(&configured)
            .unwrap();
        let mut competing_gui = NodeManager::new();
        competing_gui
            .configure_managed_data_dir(&configured)
            .unwrap();

        installer_gui.prepare_update_relaunch().await.unwrap();
        assert!(installer_gui.update_lifecycle_lock.is_some());
        assert!(
            acquire_managed_lifecycle_lock(&configured).is_err(),
            "a second GUI must not start during download/install after prepare IPC returns"
        );
        assert!(
            installer_gui.prepare_update_relaunch().await.is_err(),
            "an already-held fence must not be reported as a fresh successful prepare after a failed abort/reconciliation"
        );
        assert!(
            competing_gui.prepare_update_relaunch().await.is_err(),
            "a second NodeManager must not enter its updater transaction during the installer window"
        );
        assert!(
            installer_gui.stop().await.is_err(),
            "ordinary lifecycle commands must not accidentally release the updater fence"
        );

        installer_gui.abort_update_relaunch().await.unwrap();
        assert!(installer_gui.update_lifecycle_lock.is_none());
        assert!(installer_gui.child.is_none());
        competing_gui.prepare_update_relaunch().await.unwrap();
        assert!(competing_gui.update_lifecycle_lock.is_some());
        competing_gui.abort_update_relaunch().await.unwrap();
        assert!(competing_gui.child.is_none());
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn updater_handoff_is_a_one_way_native_fence() {
        let root = resource_test_dir("updater-one-way-handoff");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let configured = root.join("data-v3").to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();

        manager.prepare_update_relaunch().await.unwrap();
        manager.begin_update_handoff().unwrap();
        let error = manager
            .abort_update_relaunch()
            .await
            .expect_err("post-handoff abort must never resume the old node");
        assert!(error
            .to_string()
            .contains("after updater handoff has begun"));
        assert!(manager.update_lifecycle_lock.is_some());
        assert!(manager.child.is_none());

        drop(manager);
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn start_and_restart_refuse_plainly_while_an_update_holds_the_node() {
        let root = resource_test_dir("update-holds-node");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let configured = root.join("data-v3").to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        assert_eq!(manager.refuse_start_during_update(), Ok(()));

        manager.prepare_update_relaunch().await.unwrap();
        assert_eq!(
            manager.refuse_start_during_update(),
            Err(UPDATE_HOLDS_NODE.to_owned())
        );
        let contender = contend_for_lifecycle_lock(&configured);
        assert!(
            contender.contains(crate::start_fence::ALREADY_OPEN),
            "{contender}"
        );

        manager.abort_update_relaunch().await.unwrap();
        assert_eq!(manager.refuse_start_during_update(), Ok(()));

        manager.prepare_update_relaunch().await.unwrap();
        manager.begin_update_handoff().unwrap();
        assert!(manager.abort_update_relaunch().await.is_err());
        assert_eq!(
            manager.refuse_start_during_update(),
            Err(UPDATE_HOLDS_NODE.to_owned())
        );
        assert!(manager.stop().await.is_err());
        assert_eq!(
            manager.refuse_start_during_update(),
            Err(UPDATE_HOLDS_NODE.to_owned())
        );

        drop(manager);
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn fenced_update_boundary_passes_an_unresolved_receipt_and_leaves_it_armed() {
        let root = resource_test_dir("fenced-update-boundary");
        let data = root.join("data-v3");
        let (_control, _genesis) =
            receipt_control_for_executable(&data, &std::env::current_exe().unwrap());
        let configured = data.to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        let error = manager
            .prepare_update_relaunch()
            .await
            .expect_err("the ordinary boundary still refuses an unresolved receipt");
        assert!(is_managed_durability_recovery_required(&error));
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(manager.ordinary_update_boundary_is_fenced());

        manager.prepare_fenced_update_relaunch().unwrap();
        assert!(manager
            .update_lifecycle_lock
            .as_ref()
            .is_some_and(|lock| lock.namespace_guard.is_none()));
        drop(arc_crypto::secret_file::try_acquire_private_directory_namespace_lock(&data).unwrap());
        let contender = contend_for_lifecycle_lock(&configured);
        assert!(
            contender.contains(crate::start_fence::ALREADY_OPEN),
            "{contender}"
        );
        assert!(manager.prepare_fenced_update_relaunch().is_err());
        assert!(manager.prepare_update_relaunch().await.is_err());
        assert!(manager.child.is_none());
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(manager.child.is_none());
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        manager.lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        manager.prepare_fenced_update_relaunch().unwrap();
        assert!(manager.lifecycle_lock.is_none());
        let contender = contend_for_lifecycle_lock(&configured);
        assert!(
            contender.contains(crate::start_fence::ALREADY_OPEN),
            "{contender}"
        );
        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.update_lifecycle_lock.is_none());

        manager.prepare_fenced_update_relaunch().unwrap();
        manager.begin_update_handoff().unwrap();
        assert!(manager.abort_update_relaunch().await.is_err());
        assert!(manager.update_lifecycle_lock.is_some());
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fenced_update_abort_releases_owner_despite_an_inherited_descriptor() {
        let root = resource_test_dir("fenced-update-inherited-owner");
        let data = root.join("data-v3");
        let (_control, _genesis) =
            receipt_control_for_executable(&data, &std::env::current_exe().unwrap());
        let configured = data.to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        manager.prepare_fenced_update_relaunch().unwrap();
        let inherited = manager
            .update_lifecycle_lock
            .as_ref()
            .unwrap()
            .owner_lock
            .file
            .try_clone()
            .unwrap();
        let contender = contend_for_lifecycle_lock(&configured);
        assert!(
            contender.contains(crate::start_fence::ALREADY_OPEN),
            "{contender}"
        );
        manager.abort_update_relaunch().await.unwrap();
        assert!(managed_shutdown_recovery_required(&configured).unwrap());
        let owner = acquire_managed_lifecycle_lock(&configured).expect(
            "aborting the update must explicitly unlock ownership despite an inherited descriptor",
        );
        assert!(manager.child.is_none());
        drop(owner);
        drop(inherited);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn managed_lifecycle_owner_drop_releases_duplicates_without_unlocking_a_successor() {
        let root = resource_test_dir("managed-owner-duplicate");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let path = root.join("owner.lock");
        let file = arc_crypto::secret_file::create_new_private(&path).unwrap();
        let owner = ManagedLifecycleOwnerLock::acquire(file).unwrap();
        let inherited = owner.file.try_clone().unwrap();
        let probe = || arc_crypto::secret_file::open_private_read_write(&path).unwrap();
        assert!(ManagedLifecycleOwnerLock::acquire(probe()).is_err());
        drop(owner);
        let successor = ManagedLifecycleOwnerLock::acquire(probe())
            .expect("a closed owner must unlock its duplicated open-file description");
        drop(inherited);
        assert!(ManagedLifecycleOwnerLock::acquire(probe()).is_err());
        successor.release().unwrap();
        drop(ManagedLifecycleOwnerLock::acquire(probe()).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_clear_receipt_a_live_writer_or_a_pending_crash_retry_keeps_the_ordinary_boundary() {
        let root = resource_test_dir("ordinary-update-boundary");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        assert!(!manager.ordinary_update_boundary_is_fenced());

        let (_control, _genesis) =
            receipt_control_for_executable(&data, &std::env::current_exe().unwrap());
        assert!(manager.ordinary_update_boundary_is_fenced());

        let node_lock_path = data.join(".arc-node.lock");
        arc_crypto::secret_file::durably_publish_new_private(
            &node_lock_path,
            b"schema=arc.node.data-lock.v1\npid=1\n",
        )
        .unwrap();
        let node_lock = arc_crypto::secret_file::open_private_read_write(&node_lock_path).unwrap();
        node_lock.try_lock_exclusive().unwrap();
        assert!(!manager.ordinary_update_boundary_is_fenced());
        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);
        assert!(manager.ordinary_update_boundary_is_fenced());

        manager.desired_running = true;
        assert!(
            !manager.ordinary_update_boundary_is_fenced(),
            "a pending crash retry keeps its own deferral"
        );
        assert!(manager.prepare_fenced_update_relaunch().is_err());
        assert!(manager.update_lifecycle_lock.is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fenced_update_boundary_keeps_the_legacy_reconciliation_refusal() {
        let root = resource_test_dir("fenced-update-legacy");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let preserved = root.join("arc-v07");
        std::fs::create_dir(&preserved).unwrap();
        let permissions = std::fs::metadata(&preserved).unwrap().permissions();
        let configured = preserved.to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        manager.block_legacy_windows_reconciliation(
            "legacy-data migration preflight failed: legacy data directory is a symbolic link",
        );

        let error = manager
            .prepare_fenced_update_relaunch()
            .expect_err("a legacy refusal must keep the update off the preserved directory");
        assert!(error
            .to_string()
            .contains("legacy desktop node reconciliation is unresolved"));
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!preserved.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME).exists());
        assert_eq!(
            std::fs::metadata(&preserved).unwrap().permissions(),
            permissions
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn contend_for_lifecycle_lock(configured: &str) -> String {
        let configured = configured.to_owned();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = acquire_managed_lifecycle_lock(&configured)
                .err()
                .map(|error| error.to_string());
            let _ = sender.send(outcome);
        });
        receiver
            .recv_timeout(Duration::from_secs(30))
            .expect("a contender must fail at the owner lock, not wait for the install")
            .expect("a contender must not get the lease while an update holds it")
    }

    #[test]
    fn updater_resume_plan_binds_exact_config_identity_resources_and_binary_bytes() {
        let root = resource_test_dir("updater-exact-resume-plan");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let lock = acquire_managed_lifecycle_lock(&configured).unwrap();
        let binary = root.join("arc-node");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        std::fs::write(&binary, b"exact executable bytes").unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let config = NodeConfig {
            data_dir: configured,
            rpc_port: 19_090,
            p2p_port: 19_091,
            worker_threads: Some(3),
            ..NodeConfig::default()
        };
        let plan = ManagedLaunchPlan::capture(
            &config,
            &validator_key,
            &binary,
            &TestnetResources {
                seeds_file: Some(seeds),
                genesis_file: Some(genesis),
            },
        )
        .unwrap();
        let (verified_key, verified_binary, verified_resources) = plan.verify(&lock).unwrap();
        assert_eq!(verified_key, validator_key.canonicalize().unwrap());
        assert_eq!(verified_binary, binary.canonicalize().unwrap());
        assert_eq!(plan.config.rpc_port, 19_090);
        assert_eq!(plan.config.p2p_port, 19_091);
        assert_eq!(plan.config.worker_threads, Some(3));
        assert!(required_testnet_resources(&verified_resources).is_ok());

        std::fs::write(&binary, b"different executable bytes").unwrap();
        assert!(plan
            .verify(&lock)
            .unwrap_err()
            .to_string()
            .contains("executable bytes changed"));
        drop(lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    fn updater_resume_fixture(label: &str) -> (PathBuf, String, NodeManager, ManagedLaunchPlan) {
        use std::os::unix::fs::PermissionsExt as _;

        let root = resource_test_dir(label);
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let binary = root.join("arc-node-fixture");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        std::fs::write(
            &binary,
            b"#!/bin/sh\nif [ \"${1-}\" = --help ]; then\n  printf '%s\\n' '--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery'\n  exit 0\nfi\ndata_dir=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --data-dir ]; then data_dir=\"$2\"; shift 2; else shift; fi\ndone\nstarts=0\nif [ -f \"$data_dir/crash-retry-fixture-starts\" ]; then starts=$(cat \"$data_dir/crash-retry-fixture-starts\"); fi\nstarts=$((starts + 1))\nprintf '%s' \"$starts\" > \"$data_dir/crash-retry-fixture-starts\"\nif [ \"$starts\" -eq 3 ] && [ ! -f \"$data_dir/crash-retry-fixture-ack-observed\" ]; then printf bad > \"$data_dir/crash-retry-fixture-order-error\"; fi\nprintf '%s' \"$starts\" > \"$data_dir/crash-retry-fixture-started\"\nif [ \"$starts\" -eq 2 ]; then while [ ! -f \"$data_dir/.arc-desktop-control/request\" ]; do sleep 0.01; done; sleep 0.1; exit 0; fi\nexec sleep 60\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let config = NodeConfig {
            role: "observer".into(),
            model_path: None,
            data_dir: configured.clone(),
            rpc_port: 29_090,
            p2p_port: 29_091,
            worker_threads: None,
            ..NodeConfig::default()
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };
        let plan =
            ManagedLaunchPlan::capture(&config, &validator_key, &binary, &resources).unwrap();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        manager.update_lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        manager.update_restart_plan = Some(plan.clone());
        manager.update_restart_was_desired = true;
        (root, configured, manager, plan)
    }

    #[tokio::test]
    async fn auto_update_of_a_cleanly_stopped_node_holds_a_fence_and_does_not_start_it() {
        let root = resource_test_dir("auto-update-cleanly-stopped");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let preserved = data.join("operator-state");
        std::fs::write(&preserved, b"preserved operator state").unwrap();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        let preserved_crash = CrashInfo {
            exit_code: Some(17),
            message: "prior crash details must survive idle update fencing".into(),
            at_millis: 1_700_000_000_000,
        };
        *manager.crash_info.lock().await = Some(preserved_crash.clone());
        manager.durability_failure = Some("preserved durability diagnostic".into());

        assert!(!manager.ordinary_update_boundary_is_fenced());
        assert_eq!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Prepared
        );
        assert!(manager.update_fenced);
        let has_no_namespace_guard = manager
            .update_lifecycle_lock
            .as_ref()
            .is_some_and(|lock| lock.namespace_guard.is_none());
        assert!(has_no_namespace_guard);
        drop(arc_crypto::secret_file::try_acquire_private_directory_namespace_lock(&data).unwrap());
        assert!(manager.child.is_none());
        assert!(manager.update_restart_plan.is_none());
        assert!(!manager.update_restart_was_desired);
        assert!(!manager.desired_running);
        assert!(manager.refuse_start_during_update().is_err());
        let contender = contend_for_lifecycle_lock(&configured);
        assert!(
            contender.contains(crate::start_fence::ALREADY_OPEN),
            "{contender}"
        );
        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        let recorded_crash = manager.crash_info.lock().await.clone();
        assert_eq!(
            recorded_crash.as_ref().map(|info| info.exit_code),
            Some(preserved_crash.exit_code)
        );
        assert_eq!(
            recorded_crash.as_ref().map(|info| info.message.as_str()),
            Some(preserved_crash.message.as_str())
        );
        assert_eq!(
            manager.durability_failure.as_deref(),
            Some("preserved durability diagnostic")
        );

        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!manager.update_fenced);
        assert!(manager.child.is_none());
        assert!(!manager.desired_running);
        assert!(manager.refuse_start_during_update().is_ok());
        let recorded_crash = manager.crash_info.lock().await.clone();
        assert_eq!(
            recorded_crash.as_ref().map(|info| info.exit_code),
            Some(preserved_crash.exit_code)
        );
        assert_eq!(
            recorded_crash.as_ref().map(|info| info.message.as_str()),
            Some(preserved_crash.message.as_str())
        );
        assert_eq!(
            manager.durability_failure.as_deref(),
            Some("preserved durability diagnostic")
        );
        assert_eq!(
            std::fs::read(&preserved).unwrap(),
            b"preserved operator state"
        );
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());

        assert_eq!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Prepared
        );
        manager.begin_update_handoff().unwrap();
        assert!(manager.abort_update_relaunch().await.is_err());
        assert!(manager.refuse_start_during_update().is_err());
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn idle_auto_update_defers_to_a_live_data_writer_and_pending_crash_recovery() {
        let root = resource_test_dir("auto-update-idle-deferrals");
        let data = root.join("data-v3");
        let legacy_dir = root.join("legacy-v07");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        std::fs::write(&seeds, b"127.0.0.1:9000\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let configured = data.to_string_lossy().into_owned();

        let mut unconfigured = NodeManager::new();
        assert!(matches!(
            unconfigured.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(unconfigured.update_lifecycle_lock.is_none());

        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        let node_lock_path = data.join(".arc-node.lock");
        arc_crypto::secret_file::durably_publish_new_private(
            &node_lock_path,
            b"schema=arc.node.data-lock.v1\npid=1\n",
        )
        .unwrap();
        let node_lock = arc_crypto::secret_file::open_private_read_write(&node_lock_path).unwrap();
        node_lock.try_lock_exclusive().unwrap();

        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(node_data_directory_held(&data).unwrap());
        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);

        manager.desired_running = true;
        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(manager.desired_running);
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(manager.child.is_none());
        manager.desired_running = false;

        manager.lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(manager.lifecycle_lock.is_some());
        assert!(manager.update_lifecycle_lock.is_none());
        manager.lifecycle_lock = None;

        let external_owner = acquire_managed_lifecycle_lock(&configured).unwrap();
        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!manager.update_fenced);
        drop(external_owner);

        let legacy_config = NodeConfig {
            data_dir: configured.clone(),
            ..NodeConfig::default()
        };
        let notice = DataMigrationNotice {
            legacy_data_dir: legacy_dir.to_string_lossy().into_owned(),
            active_data_dir: configured.clone(),
            migrated_at: 1,
            reason: "legacy data preserved".into(),
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };
        manager
            .configure_legacy_windows_stop_context(
                &legacy_config,
                &notice,
                Zeroizing::new("legacy seed stays private".into()),
                &resources,
            )
            .unwrap();
        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(manager.legacy_windows_stop_context.is_some());
        assert!(manager.update_lifecycle_lock.is_none());
        manager.legacy_windows_stop_context = None;

        manager.block_legacy_windows_reconciliation("legacy migration unresolved");
        let legacy_error = manager.prepare_auto_update_relaunch().await.unwrap_err();
        assert!(
            legacy_error
                .to_string()
                .contains("legacy desktop node reconciliation is unresolved"),
            "{legacy_error}"
        );
        assert!(manager.update_lifecycle_lock.is_none());
        manager.legacy_windows_stop_error = None;

        assert_eq!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Prepared
        );
        manager.abort_update_relaunch().await.unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_auto_update_post_lock_race_and_io_error_release_fence_without_masking() {
        let root = resource_test_dir("auto-update-post-lock-race");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();

        let mut race_calls = 0usize;
        let raced = manager
            .prepare_idle_auto_update_relaunch_with_probe(|path| {
                race_calls += 1;
                if race_calls == 1 {
                    Ok(false)
                } else {
                    assert!(
                        probe_existing_managed_lifecycle_owner(&path.to_string_lossy()).is_err(),
                        "post-lock probe must execute while the owner fence is held"
                    );
                    Ok(true)
                }
            })
            .unwrap();
        assert_eq!(race_calls, 2);
        assert!(matches!(
            raced,
            crate::auto_update::PrepareResult::Busy { active_jobs: 0, .. }
        ));
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!manager.update_fenced);
        assert!(manager.refuse_start_during_update().is_ok());
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());

        let mut post_error_calls = 0usize;
        let post_error = manager
            .prepare_idle_auto_update_relaunch_with_probe(|path| {
                post_error_calls += 1;
                if post_error_calls == 1 {
                    Ok(false)
                } else {
                    assert!(
                        probe_existing_managed_lifecycle_owner(&path.to_string_lossy()).is_err(),
                        "post-lock probe must execute while the owner fence is held"
                    );
                    Err(std::io::Error::other("simulated post-lock io error"))
                }
            })
            .unwrap_err();
        assert_eq!(post_error_calls, 2);
        assert!(
            post_error
                .to_string()
                .contains("simulated post-lock io error"),
            "{post_error}"
        );
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!manager.update_fenced);
        assert!(manager.refuse_start_during_update().is_ok());
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());

        let pre_error = manager
            .prepare_idle_auto_update_relaunch_with_probe(|_| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated pre-lock io error",
                ))
            })
            .unwrap_err();
        assert!(
            pre_error
                .to_string()
                .contains("simulated pre-lock io error"),
            "{pre_error}"
        );
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!manager.update_fenced);
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn idle_auto_update_rejects_linked_data_before_repairing_a_held_external_lock() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = resource_test_dir("auto-update-linked-data-no-mutation");
        let outside = root.join("outside");
        arc_crypto::secret_file::secure_private_directory_tree(&outside).unwrap();
        let linked_data = root.join("data-v3");
        let mut manager = NodeManager::new();
        manager
            .configure_managed_data_dir(&linked_data.to_string_lossy())
            .unwrap();
        let lock_path = outside.join(".arc-node.lock");
        arc_crypto::secret_file::durably_publish_new_private(&lock_path, b"operator lock").unwrap();
        let node_lock = arc_crypto::secret_file::open_private_read_write(&lock_path).unwrap();
        node_lock.try_lock_exclusive().unwrap();
        std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&outside, &linked_data).unwrap();

        let error = manager.prepare_auto_update_relaunch().await.unwrap_err();
        assert!(
            error.to_string().contains("linked/non-directory"),
            "{error}"
        );
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(!manager.update_fenced);
        assert_eq!(std::fs::read(&lock_path).unwrap(), b"operator lock");
        assert_eq!(
            std::fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777,
            0o640,
            "reject linked ancestry before a repairing open changes the target permissions"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn idle_auto_update_never_signals_a_detached_process_and_defers_for_unreaped_child() {
        struct KillOnDrop(std::process::Child);
        impl Drop for KillOnDrop {
            fn drop(&mut self) {
                if self.0.try_wait().ok().flatten().is_none() {
                    let _ = self.0.kill();
                }
                let _ = self.0.wait();
            }
        }

        let root = resource_test_dir("auto-update-detached-untouched");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let genesis = data.join("receipt-genesis.toml");
        arc_crypto::secret_file::durably_publish_new_private(
            &genesis,
            b"[chain]\nname='desktop-idle-update-test'\n",
        )
        .unwrap();
        let control = prepare_desktop_shutdown_control(&data).unwrap();
        let mut detached = KillOnDrop(
            std::process::Command::new("/bin/bash")
                .arg("-c")
                .arg("read -t 30 _ || true; exit 0")
                .arg("arc-node")
                .arg("--data-dir")
                .arg(&data)
                .arg("--desktop-shutdown-token-file")
                .arg(&control.token_file)
                .arg("--genesis")
                .arg(&genesis)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("spawn disposable detached stand-in"),
        );

        let mut system = sysinfo::System::new();
        refresh_process_command_metadata(&mut system);
        let process = system
            .process(sysinfo::Pid::from_u32(detached.0.id()))
            .expect("detached stand-in must be observable before testing update isolation");
        let observed_control = desktop_shutdown_control_from_command(process.cmd())
            .expect("detached stand-in shutdown arguments must be valid")
            .expect("detached stand-in must retain the shutdown arguments used by discovery");
        assert_eq!(observed_control.data_dir, data);
        assert_eq!(
            unique_command_flag_value(process.cmd(), "--genesis"),
            Some(genesis.as_os_str())
        );

        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        let result = manager.prepare_auto_update_relaunch().await.unwrap();
        assert_eq!(result, crate::auto_update::PrepareResult::Prepared);
        assert!(
            !control.request_file.exists(),
            "idle auto-update must never publish a detached shutdown request"
        );
        assert!(
            detached.0.try_wait().unwrap().is_none(),
            "idle auto-update must never stop or signal a detached writer"
        );
        manager.abort_update_relaunch().await.unwrap();
        assert!(!control.request_file.exists());
        assert!(detached.0.try_wait().unwrap().is_none());
        drop(detached);

        let mut exited_child = Command::new("sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("spawn short-lived child");
        exited_child.wait().await.unwrap();
        manager.child = Some(exited_child);
        assert!(manager.pid().is_none());
        assert!(matches!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Busy { .. }
        ));
        assert!(manager.update_lifecycle_lock.is_none());
        manager.child = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn auto_update_drained_worker_stops_then_abort_restores_exact_launch() {
        use arc_crypto::secret_file::*;
        let (root, configured, mut manager, _plan) = updater_resume_fixture("auto-update-drained");
        manager.abort_update_relaunch().await.unwrap();
        let original_pid = manager.pid().unwrap();
        let control = manager.shutdown_control.as_ref().unwrap();
        let data = control.data_dir.clone();
        let token = control.token_bytes().unwrap();
        let nonce = control.receipt_nonce.unwrap();
        let executable = control.receipt_executable.clone().unwrap();
        let genesis = control.receipt_genesis.clone().unwrap();
        let responder = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(request) =
                        take_desktop_worker_quiescence_request(&data, original_pid, &token, &nonce)
                            .unwrap()
                    {
                        acknowledge_desktop_shutdown_receipt(
                            &data,
                            &token,
                            &nonce,
                            &executable,
                            &genesis,
                        )
                        .unwrap();
                        publish_desktop_worker_quiescence_response(
                            &data,
                            DesktopWorkerQuiescenceResponse {
                                pid: original_pid,
                                receipt_nonce: nonce,
                                request_id: request.request_id,
                                status: DesktopWorkerQuiescenceStatus::Quiesced,
                                active_jobs: 0,
                            },
                        )
                        .unwrap();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        });
        assert_eq!(
            manager.prepare_auto_update_relaunch().await.unwrap(),
            crate::auto_update::PrepareResult::Prepared
        );
        responder.await.unwrap();
        assert!(manager.child.is_none());
        assert!(manager.update_lifecycle_lock.is_some());
        assert!(manager.update_restart_plan.is_some());
        assert!(acquire_managed_lifecycle_lock(&configured).is_err());
        manager.abort_update_relaunch().await.unwrap();
        assert_ne!(manager.pid().unwrap(), original_pid);
        assert!(manager.desired_running);
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(manager.auto_quiescence.is_none());
        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn auto_update_busy_worker_keeps_same_child_running() {
        use arc_crypto::secret_file::*;
        let (root, _configured, mut manager, _plan) = updater_resume_fixture("auto-update-busy");
        manager.abort_update_relaunch().await.unwrap();
        let pid = manager.pid().unwrap();
        let control = manager.shutdown_control.as_ref().unwrap();
        let data = control.data_dir.clone();
        let token = control.token_bytes().unwrap();
        let nonce = control.receipt_nonce.unwrap();
        let responder = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(request) =
                        take_desktop_worker_quiescence_request(&data, pid, &token, &nonce).unwrap()
                    {
                        publish_desktop_worker_quiescence_response(
                            &data,
                            DesktopWorkerQuiescenceResponse {
                                pid,
                                receipt_nonce: nonce,
                                request_id: request.request_id,
                                status: DesktopWorkerQuiescenceStatus::Busy,
                                active_jobs: 2,
                            },
                        )
                        .unwrap();
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        });
        let result = manager.prepare_auto_update_relaunch().await.unwrap();
        responder.await.unwrap();
        assert!(matches!(
            result,
            crate::auto_update::PrepareResult::Busy { active_jobs: 2, .. }
        ));
        assert_eq!(manager.pid(), Some(pid));
        assert!(manager
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none());
        assert!(manager.desired_running);
        assert!(manager.auto_quiescence.is_none());
        assert!(manager.update_lifecycle_lock.is_none());
        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_managed_node_starts_at_low_priority() {
        let (root, _configured, mut manager, _plan) = updater_resume_fixture("low-priority-start");
        manager.abort_update_relaunch().await.unwrap();
        let pid = manager.pid().unwrap();
        let nice = process_nice(pid);
        assert!(
            nice >= NODE_NICE,
            "the node must start at nice {NODE_NICE} or lower priority, not {nice}"
        );
        assert_eq!(unlowered_priority_warning(pid), None);

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_node_that_could_not_be_lowered_still_starts_and_is_logged() {
        if process_nice(std::process::id()) >= NODE_NICE {
            return;
        }
        let mut cmd = Command::new("sleep");
        cmd.arg("60");
        set_child_nice(&mut cmd, -5);
        let mut child = cmd
            .spawn()
            .expect("a refused priority change must not stop the spawn");
        let pid = child.id().expect("the child is running");

        let warning = unlowered_priority_warning(pid).expect("the unlowered node is reported");
        assert!(warning.contains("low priority"), "{warning}");

        let manager = NodeManager::new();
        report_unlowered_priority(&manager.logs, Some(pid));
        let logged = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let found =
                    manager.logs.lock().await.iter().any(|entry| {
                        entry.level == "warn" && entry.message.contains("low priority")
                    });
                if found {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        logged.expect("the unlowered node is logged as a warning");
    }

    #[cfg(unix)]
    #[test]
    fn only_a_node_above_low_priority_is_reported() {
        assert_eq!(low_priority_warning(NODE_NICE), None);
        assert_eq!(low_priority_warning(NODE_NICE + 5), None);
        for nice in [0, -1, -5] {
            let warning = low_priority_warning(nice).expect("above low priority");
            assert!(warning.contains(&format!("nice value {nice}")), "{warning}");
            assert!(warning.contains("jobs still run"), "{warning}");
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn the_managed_node_starts_below_normal_priority() {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetPriorityClass, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let mut cmd = Command::new("ping");
        cmd.args(["-n", "60", "127.0.0.1"]).stdout(Stdio::null());
        configure_node_process(&mut cmd);
        let mut child = cmd.spawn().expect("spawn a disposable Windows process");
        let pid = child.id().expect("the child is running");
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
        let class = unsafe { GetPriorityClass(handle) };
        unsafe {
            CloseHandle(handle);
        }
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        assert_eq!(class, 0x0000_4000);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn auto_update_cancelled_unconsumed_drain_aborts_without_stopping_child() {
        let (root, _configured, mut manager, _plan) = updater_resume_fixture("auto-update-cancel");
        manager.abort_update_relaunch().await.unwrap();
        let pid = manager.pid().unwrap();
        assert!(tokio::time::timeout(
            Duration::from_millis(100),
            manager.prepare_auto_update_relaunch()
        )
        .await
        .is_err());
        assert!(manager.auto_quiescence.is_some());
        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.auto_quiescence.is_none());
        assert_eq!(manager.pid(), Some(pid));
        assert!(manager
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none());
        assert!(manager.desired_running);
        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancellation_after_spawn_keeps_owned_child_and_lifecycle_lock() {
        let (root, configured, manager, _plan) =
            updater_resume_fixture("post-spawn-cancellation-fence");
        let manager = Arc::new(tokio::sync::Mutex::new(manager));
        let crash_info = manager.lock().await.crash_info.clone();
        let held_crash_info = crash_info.lock().await;

        let aborting_manager = manager.clone();
        let task =
            tokio::spawn(
                async move { aborting_manager.lock().await.abort_update_relaunch().await },
            );
        let marker = Path::new(&configured).join("crash-retry-fixture-started");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !marker.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fixture child must spawn while crash status is contended");
        tokio::task::yield_now().await;
        assert!(
            !task.is_finished(),
            "post-start status update must be blocked"
        );

        task.abort();
        let _ = task.await;
        drop(held_crash_info);
        let mut manager_state = manager.lock().await;
        assert!(manager_state.child.is_some());
        assert!(manager_state.lifecycle_lock.is_some());
        assert!(manager_state.desired_running);
        assert!(acquire_managed_lifecycle_lock(&configured).is_err());

        let mut child = manager_state.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager_state.clear_desired_running();
        manager_state.shutdown_control = None;
        manager_state.lifecycle_lock = None;
        manager_state.active_launch_plan = None;
        drop(manager_state);
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_download_abort_atomically_resumes_the_exact_pre_update_node() {
        let (root, configured, mut manager, _plan) =
            updater_resume_fixture("updater-atomic-resume");

        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.child.is_some());
        assert!(manager.lifecycle_lock.is_some());
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(manager.update_restart_plan.is_none());
        assert!(
            acquire_managed_lifecycle_lock(&configured).is_err(),
            "the same lifecycle guard must remain continuously owned by the resumed child"
        );

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.shutdown_control = None;
        manager.lifecycle_lock = None;
        manager.active_launch_plan = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn crashed_owned_child_restarts_exact_plan_under_same_lifecycle_lock() {
        assert_crash_retry_preserves_exact_plan(false).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exhausted_crash_budget_restarts_exact_plan_under_same_lifecycle_lock() {
        assert_crash_retry_preserves_exact_plan(true).await;
    }

    #[cfg(unix)]
    async fn wait_for_crash_fixture_start(configured: &str, expected: u8) {
        let marker = Path::new(configured).join("crash-retry-fixture-started");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if std::fs::read_to_string(&marker).ok().as_deref() == Some(&expected.to_string()) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("fixture must reach the expected launch before proceeding");
    }

    #[cfg(unix)]
    async fn assert_crash_retry_preserves_exact_plan(slow: bool) {
        let (root, configured, mut manager, _plan) = updater_resume_fixture(if slow {
            "slow-crash-retry-exact-launch"
        } else {
            "crash-retry-exact-launch"
        });
        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.desired_running);
        let first_pid = manager.pid().unwrap();
        wait_for_crash_fixture_start(&configured, 1).await;
        let expected_attempts = if slow { MAX_CRASH_RESTARTS } else { 1 };
        if slow {
            manager.set_crash_autostart_enabled(true);
            manager.crash_restart_policy.restarts_attempted = MAX_CRASH_RESTARTS;
        }

        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(manager.lifecycle_lock.is_some());
        assert_eq!(
            manager.crash_restart_policy.restarts_attempted,
            expected_attempts
        );
        assert_eq!(manager.crash_retry_in_secs().is_some(), slow);

        manager.crash_restart_policy.retry_at = Some(Instant::now());

        let mut control = prepare_desktop_shutdown_control(Path::new(&configured)).unwrap();
        control
            .bind_receipt_identity(&_plan.binary.path, &_plan.genesis.path)
            .unwrap();
        let request = control.request_file.clone();
        let data_dir = control.data_dir.clone();
        let token = control.token_bytes().unwrap();
        let nonce = control.receipt_nonce.unwrap();
        let executable = control.receipt_executable.clone().unwrap();
        let genesis = control.receipt_genesis.clone().unwrap();
        let ack_marker = Path::new(&configured).join("crash-retry-fixture-ack-observed");
        let ack_task = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !request.is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("recovery stop must publish its authenticated request");
            arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
                &data_dir,
                &token,
                &nonce,
                &executable,
                &genesis,
            )
            .unwrap();
            std::fs::write(ack_marker, b"acknowledged").unwrap();
        });
        manager.supervise_managed_node().await;
        ack_task.await.unwrap();
        wait_for_crash_fixture_start(&configured, 3).await;
        assert!(
            !Path::new(&configured)
                .join("crash-retry-fixture-order-error")
                .exists(),
            "normal launch must wait for the authenticated recovery ACK"
        );
        let second_pid = manager.pid().expect("automatic retry must spawn child");
        assert_ne!(first_pid, second_pid);
        assert!(manager.desired_running);
        assert_eq!(
            manager.crash_restart_policy.restarts_attempted, expected_attempts,
            "an internal retry must not reset the bounded restart budget"
        );
        assert!(
            acquire_managed_lifecycle_lock(&configured).is_err(),
            "the same lock must fence a second writer across crash and retry"
        );

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.clear_desired_running();
        manager.shutdown_control = None;
        manager.lifecycle_lock = None;
        manager.active_launch_plan = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn update_prepare_defers_without_erasing_pending_crash_retry() {
        let (root, _configured, mut manager, plan) =
            updater_resume_fixture("update-defers-pending-crash-retry");
        manager.abort_update_relaunch().await.unwrap();
        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        let retry_at = manager.crash_restart_policy.retry_at;
        assert!(manager.child.is_none());
        assert!(manager.desired_running);
        assert!(retry_at.is_some());

        let error = manager
            .prepare_update_relaunch()
            .await
            .expect_err("update must defer while exact-plan automatic recovery is pending");
        assert!(error.to_string().contains("crash recovery is pending"));
        assert!(!manager.slow_crash_wait_pending());
        assert!(!manager.ordinary_update_boundary_is_fenced());
        assert!(manager.prepare_fenced_update_relaunch().is_err());
        assert!(manager.desired_running);
        assert!(manager.child.is_none());
        assert!(manager.lifecycle_lock.is_some());
        assert_eq!(
            manager.active_launch_plan.as_ref().unwrap().binary.path,
            plan.binary.path
        );
        assert_eq!(manager.crash_restart_policy.retry_at, retry_at);

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    impl NodeManager {
        pub(crate) fn enter_slow_crash_wait_for_test(&mut self, configured: &str) {
            self.configure_managed_data_dir(configured).unwrap();
            self.lifecycle_lock = Some(acquire_managed_lifecycle_lock(configured).unwrap());
            self.desired_running = true;
            self.crash_restart_policy.auto_start_enabled = true;
            self.crash_restart_policy.restarts_attempted = MAX_CRASH_RESTARTS;
            self.crash_restart_policy
                .schedule_after_crash(Instant::now());
        }

        pub(crate) fn enter_fast_crash_recovery_for_test(&mut self, configured: &str) {
            self.configure_managed_data_dir(configured).unwrap();
            self.lifecycle_lock = Some(acquire_managed_lifecycle_lock(configured).unwrap());
            self.desired_running = true;
            self.crash_restart_policy.restarts_attempted = 0;
            self.crash_restart_policy
                .schedule_after_crash(Instant::now());
        }

        pub(crate) fn retain_lifecycle_lock_for_test(&mut self, configured: &str) {
            self.configure_managed_data_dir(configured).unwrap();
            self.lifecycle_lock = Some(acquire_managed_lifecycle_lock(configured).unwrap());
            self.desired_running = false;
        }

        pub(crate) fn attach_live_child_for_test(&mut self) {
            #[cfg(unix)]
            let child = Command::new("sleep")
                .arg("60")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn disposable Unix sleep child");
            #[cfg(windows)]
            let child = Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn disposable Windows ping child");
            self.child = Some(child);
        }

        pub(crate) async fn kill_test_child(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            self.clear_desired_running();
            self.lifecycle_lock = None;
            self.active_launch_plan = None;
        }
    }

    #[cfg(unix)]
    async fn slow_crash_wait_fixture(
        label: &str,
    ) -> (PathBuf, String, NodeManager, ManagedLaunchPlan) {
        let (root, configured, mut manager, plan) = updater_resume_fixture(label);
        manager.abort_update_relaunch().await.unwrap();
        wait_for_crash_fixture_start(&configured, 1).await;
        manager.set_crash_autostart_enabled(true);
        manager.crash_restart_policy.restarts_attempted = MAX_CRASH_RESTARTS;
        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(manager.slow_crash_wait_pending());
        assert!(manager.crash_retry_in_secs().is_some());
        assert!(manager.lifecycle_lock.is_some());
        (root, configured, manager, plan)
    }

    #[cfg(unix)]
    fn fixture_launches(configured: &str) -> String {
        std::fs::read_to_string(Path::new(configured).join("crash-retry-fixture-starts")).unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn slow_crash_wait_yields_to_the_update_and_never_relaunches() {
        let (root, configured, mut manager, _plan) =
            slow_crash_wait_fixture("slow-crash-wait-update-handoff").await;
        assert!(managed_shutdown_recovery_required(&configured).unwrap());
        assert!(manager.ordinary_update_boundary_is_fenced());

        manager.prepare_fenced_update_relaunch().unwrap();
        assert!(!manager.desired_running);
        assert!(manager.crash_retry_in_secs().is_none());
        assert!(manager.lifecycle_lock.is_none());
        assert!(manager.active_launch_plan.is_none());
        assert!(manager.update_lifecycle_lock.is_some());
        assert!(manager.refuse_start_during_update().is_err());
        let contender = contend_for_lifecycle_lock(&configured);
        assert_eq!(contender, crate::start_fence::ALREADY_OPEN);

        manager
            .update_suspended_crash_retry
            .as_mut()
            .unwrap()
            .policy
            .retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert_eq!(fixture_launches(&configured), "1");

        manager.begin_update_handoff().unwrap();
        assert!(manager.update_suspended_crash_retry.is_none());
        assert!(manager.abort_update_relaunch().await.is_err());
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(!manager.desired_running);
        assert_eq!(fixture_launches(&configured), "1");
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn aborted_update_returns_the_slow_crash_wait_under_the_same_lease() {
        let (root, configured, mut manager, plan) =
            slow_crash_wait_fixture("slow-crash-wait-update-abort").await;
        let retry_at = manager.crash_restart_policy.retry_at;
        let slow_attempts = manager.crash_restart_policy.slow_restarts_attempted;

        manager.prepare_fenced_update_relaunch().unwrap();
        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.update_lifecycle_lock.is_none());
        assert!(manager.update_suspended_crash_retry.is_none());
        assert!(manager.desired_running);
        assert!(manager.slow_crash_wait_pending());
        assert!(manager.crash_retry_in_secs().is_some());
        assert_eq!(manager.crash_restart_policy.retry_at, retry_at);
        assert_eq!(
            manager.crash_restart_policy.slow_restarts_attempted,
            slow_attempts
        );
        assert_eq!(
            manager.active_launch_plan.as_ref().unwrap().binary.path,
            plan.binary.path
        );
        assert!(manager.lifecycle_lock.is_some());
        let contender = contend_for_lifecycle_lock(&configured);
        assert_eq!(contender, crate::start_fence::ALREADY_OPEN);
        assert_eq!(fixture_launches(&configured), "1");

        manager.prepare_fenced_update_relaunch().unwrap();
        manager.set_crash_autostart_enabled(false);
        manager.abort_update_relaunch().await.unwrap();
        assert!(!manager.desired_running);
        assert!(manager.crash_retry_in_secs().is_none());
        assert!(manager.lifecycle_lock.is_none());
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert_eq!(fixture_launches(&configured), "1");

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn ordinary_update_prepare_sets_aside_a_slow_crash_wait() {
        let root = resource_test_dir("ordinary-update-slow-crash-wait");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let mut manager = NodeManager::new();
        manager.enter_slow_crash_wait_for_test(&configured);
        assert!(manager.slow_crash_wait_pending());
        assert!(!managed_shutdown_recovery_required(&configured).unwrap());
        assert!(manager.ordinary_update_boundary_is_fenced());

        manager.prepare_update_relaunch().await.unwrap();
        assert!(!manager.desired_running);
        assert!(manager.crash_retry_in_secs().is_none());
        assert!(manager.update_lifecycle_lock.is_some());
        assert!(manager.update_restart_plan.is_none());
        assert!(!manager.update_restart_was_desired);
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());

        manager.abort_update_relaunch().await.unwrap();
        assert!(!manager.desired_running);
        assert!(manager.crash_retry_in_secs().is_none());
        assert!(manager
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("could not return the exact launch")));
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn crash_retry_refuses_changed_genesis_and_keeps_durability_receipt() {
        let (root, _configured, mut manager, plan) =
            updater_resume_fixture("crash-retry-changed-genesis");
        manager.abort_update_relaunch().await.unwrap();
        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        std::fs::write(&plan.genesis.path, b"[chain]\nname='tampered'\n").unwrap();

        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(!manager.desired_running);
        assert!(manager
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("genesis identity bytes changed")));
        assert!(
            arc_crypto::secret_file::desktop_shutdown_receipt_exists(Path::new(
                &plan.config.data_dir
            ))
            .unwrap()
        );

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn crash_retry_refuses_changed_executable_and_keeps_durability_receipt() {
        let (root, _configured, mut manager, plan) =
            updater_resume_fixture("crash-retry-changed-binary");
        manager.abort_update_relaunch().await.unwrap();
        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        std::fs::write(&plan.binary.path, b"changed executable bytes").unwrap();

        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(!manager.desired_running);
        assert!(manager
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("executable bytes changed")));
        assert!(
            arc_crypto::secret_file::desktop_shutdown_receipt_exists(Path::new(
                &plan.config.data_dir
            ))
            .unwrap()
        );

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn crash_retry_stops_when_launch_plan_or_lifecycle_lock_is_missing() {
        let mut no_plan = NodeManager::new();
        no_plan.desired_running = true;
        no_plan.crash_restart_policy.retry_at = Some(Instant::now());
        no_plan.supervise_managed_node().await;
        assert!(!no_plan.desired_running);
        assert!(no_plan
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash
                .message
                .contains("exact prior launch plan is unavailable")));

        let (root, _configured, mut no_lock, plan) =
            updater_resume_fixture("crash-retry-missing-lock");
        no_lock.update_lifecycle_lock = None;
        no_lock.active_launch_plan = Some(plan);
        no_lock.desired_running = true;
        no_lock.crash_restart_policy.retry_at = Some(Instant::now());
        no_lock.supervise_managed_node().await;
        assert!(!no_lock.desired_running);
        assert!(no_lock
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("lifecycle lock is unavailable")));
        drop(no_lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    const TEST_PORT_RANGE_START: u16 = 38_000;
    const TEST_PORT_RANGE_END_EXCLUSIVE: u16 = 58_000;
    const TEST_PORT_RANGE_STRIDE: u16 = 100;
    const TEST_PORT_FALLBACK_SLOTS: u16 = 5;
    const TEST_PORT_FALLBACK_STEP: u16 = 10;
    const TEST_PORT_RANGE_MAX_OFFSET: u16 =
        (TEST_PORT_FALLBACK_SLOTS - 1) * TEST_PORT_FALLBACK_STEP + 1;

    struct TestPortRangeAllocator {
        start: u16,
        end_exclusive: u16,
        stride: u16,
        next_base: std::sync::atomic::AtomicU32,
    }

    impl TestPortRangeAllocator {
        const fn new(start: u16, end_exclusive: u16, stride: u16) -> Self {
            assert!(stride > TEST_PORT_RANGE_MAX_OFFSET);
            Self {
                start,
                end_exclusive,
                stride,
                next_base: std::sync::atomic::AtomicU32::new(start as u32),
            }
        }

        fn next_candidate(&self) -> Option<u16> {
            let end_exclusive = u32::from(self.end_exclusive);
            let stride = u32::from(self.stride);
            let max_offset = u32::from(TEST_PORT_RANGE_MAX_OFFSET);
            loop {
                let current = self.next_base.load(std::sync::atomic::Ordering::Acquire);
                let max_port = current.checked_add(max_offset)?;
                if max_port >= end_exclusive {
                    return None;
                }
                let next = current.saturating_add(stride);
                if self
                    .next_base
                    .compare_exchange_weak(
                        current,
                        next,
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return u16::try_from(current).ok();
                }
            }
        }

        fn reserve_with(
            &self,
            mut is_range_available: impl FnMut(u16) -> bool,
        ) -> Result<(u16, u16), String> {
            let mut probed = 0usize;
            while let Some(base) = self.next_candidate() {
                probed += 1;
                if is_range_available(base) {
                    let p2p = base.checked_add(1).ok_or_else(|| {
                        format!(
                            "test port range allocator overflowed p2p port for base {base} in {}..{}",
                            self.start, self.end_exclusive
                        )
                    })?;
                    return Ok((base, p2p));
                }
            }
            Err(format!(
                "exhausted monotonic 5-slot test port range allocator {}..{} (stride {}, probed {} candidates)",
                self.start, self.end_exclusive, self.stride, probed
            ))
        }

        fn reserve_live(&self) -> Result<(u16, u16), String> {
            self.reserve_with(probe_test_port_range_available)
        }
    }

    fn probe_test_port_range_available(base: u16) -> bool {
        let mut tcp = Vec::with_capacity(usize::from(TEST_PORT_FALLBACK_SLOTS));
        let mut udp = Vec::with_capacity(usize::from(TEST_PORT_FALLBACK_SLOTS));
        for slot in 0..TEST_PORT_FALLBACK_SLOTS {
            let Some(offset) = slot.checked_mul(TEST_PORT_FALLBACK_STEP) else {
                return false;
            };
            let Some(rpc) = base.checked_add(offset) else {
                return false;
            };
            let Some(p2p) = rpc.checked_add(1) else {
                return false;
            };
            match (
                TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, rpc)),
                UdpSocket::bind((std::net::Ipv4Addr::LOCALHOST, p2p)),
            ) {
                (Ok(listener), Ok(socket)) => {
                    tcp.push(listener);
                    udp.push(socket);
                }
                _ => return false,
            }
        }
        drop(udp);
        drop(tcp);
        true
    }

    #[cfg(unix)]
    static TEST_PORT_RANGE_ALLOCATOR: TestPortRangeAllocator = TestPortRangeAllocator::new(
        TEST_PORT_RANGE_START,
        TEST_PORT_RANGE_END_EXCLUSIVE,
        TEST_PORT_RANGE_STRIDE,
    );

    #[cfg(unix)]
    fn reserve_test_port_range() -> (u16, u16) {
        TEST_PORT_RANGE_ALLOCATOR
            .reserve_live()
            .unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn test_port_range_allocator_is_monotonic_skips_busy_ranges_and_fails_on_exhaustion() {
        let default_allocator = TestPortRangeAllocator::new(
            TEST_PORT_RANGE_START,
            TEST_PORT_RANGE_END_EXCLUSIVE,
            TEST_PORT_RANGE_STRIDE,
        );
        let mut default_ranges = Vec::new();
        while let Ok(pair) = default_allocator.reserve_with(|_| true) {
            default_ranges.push(pair);
        }
        assert_eq!(default_ranges.len(), 200);
        assert_eq!(default_ranges.first().copied(), Some((38_000, 38_001)));
        let (last_rpc, last_p2p) = *default_ranges.last().unwrap();
        assert_eq!((last_rpc, last_p2p), (57_900, 57_901));
        assert!(last_rpc + TEST_PORT_RANGE_MAX_OFFSET < TEST_PORT_RANGE_END_EXCLUSIVE);
        for pair in default_ranges.windows(2) {
            assert_eq!(pair[1].0 - pair[0].0, TEST_PORT_RANGE_STRIDE);
            assert!(pair[0].0 + TEST_PORT_RANGE_MAX_OFFSET < pair[1].0);
        }

        let allocator = TestPortRangeAllocator::new(40_000, 40_500, TEST_PORT_RANGE_STRIDE);
        let mut probed = Vec::new();

        let first = allocator
            .reserve_with(|base| {
                probed.push(base);
                true
            })
            .expect("first range must succeed");
        assert_eq!(first, (40_000, 40_001));

        let second = allocator
            .reserve_with(|base| {
                probed.push(base);
                (0..TEST_PORT_FALLBACK_SLOTS).all(|slot| {
                    let rpc = base + slot * TEST_PORT_FALLBACK_STEP;
                    let p2p = rpc + 1;
                    rpc != 40_120 && p2p != 40_241
                })
            })
            .expect("busy tcp/udp fallback slots must advance to next disjoint range");
        assert_eq!(second, (40_300, 40_301));

        let third = allocator
            .reserve_with(|base| {
                probed.push(base);
                true
            })
            .expect("allocator must never reissue earlier released or skipped ranges");
        assert_eq!(third, (40_400, 40_401));

        let exhausted = allocator
            .reserve_with(|base| {
                probed.push(base);
                true
            })
            .expect_err("allocator must fail clearly once exhausted");
        assert!(exhausted.contains("exhausted"), "{exhausted}");
        assert!(exhausted.contains("40000..40500"), "{exhausted}");
        assert!(exhausted.contains("probed 0 candidates"), "{exhausted}");

        let still_exhausted = allocator
            .reserve_with(|base| {
                probed.push(base);
                true
            })
            .expect_err("exhausted allocator must never wrap around");
        assert!(still_exhausted.contains("exhausted"), "{still_exhausted}");
        assert_eq!(probed, [40_000, 40_100, 40_200, 40_300, 40_400]);

        let undersized = TestPortRangeAllocator::new(40_000, 40_041, TEST_PORT_RANGE_STRIDE);
        let undersized_err = undersized
            .reserve_with(|_| true)
            .expect_err("range narrower than 5 fallback slots must fail immediately");
        assert!(undersized_err.contains("exhausted"), "{undersized_err}");
        assert!(
            undersized_err.contains("probed 0 candidates"),
            "{undersized_err}"
        );

        let exact_fit = TestPortRangeAllocator::new(40_000, 40_042, TEST_PORT_RANGE_STRIDE);
        assert_eq!(exact_fit.reserve_with(|_| true).unwrap(), (40_000, 40_001));
        assert!(exact_fit.reserve_with(|_| true).is_err());
    }

    #[test]
    fn test_port_range_allocator_issues_disjoint_ranges_across_parallel_threads() {
        let allocator = Arc::new(TestPortRangeAllocator::new(
            40_000,
            48_000,
            TEST_PORT_RANGE_STRIDE,
        ));
        let probed_bases = Arc::new(std::sync::Mutex::new(Vec::new()));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::with_capacity(8);

        for _ in 0..8 {
            let allocator = Arc::clone(&allocator);
            let probed_bases = Arc::clone(&probed_bases);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut allocated = Vec::new();
                loop {
                    match allocator.reserve_with(|base| {
                        probed_bases.lock().unwrap().push(base);
                        base % 500 != 0
                    }) {
                        Ok(pair) => allocated.push(pair),
                        Err(error) => {
                            assert!(error.contains("exhausted"), "{error}");
                            break;
                        }
                    }
                }
                allocated
            }));
        }

        let mut all_allocated = Vec::new();
        for handle in handles {
            all_allocated.extend(handle.join().unwrap());
        }

        let probed = probed_bases.lock().unwrap();
        assert_eq!(probed.len(), 80);
        let unique_probed: std::collections::HashSet<u16> = probed.iter().copied().collect();
        assert_eq!(unique_probed.len(), 80);
        drop(probed);

        assert_eq!(all_allocated.len(), 64);
        let mut all_ports = std::collections::HashSet::with_capacity(640);
        for (rpc, p2p) in all_allocated {
            assert_eq!(p2p, rpc + 1);
            assert_ne!(rpc % 500, 0);
            for slot in 0..TEST_PORT_FALLBACK_SLOTS {
                let offset = slot * TEST_PORT_FALLBACK_STEP;
                assert!(all_ports.insert(rpc + offset));
                assert!(all_ports.insert(p2p + offset));
            }
        }
        assert_eq!(all_ports.len(), 640);
    }

    #[test]
    fn test_port_range_allocator_live_probes_skip_busy_tcp_and_udp_without_reissuing() {
        let finder = TestPortRangeAllocator::new(33_000, 37_900, TEST_PORT_RANGE_STRIDE);

        let (tcp_busy_base, _) = finder
            .reserve_live()
            .expect("find free base for TCP probe regression");
        let tcp_blocker = TcpListener::bind((
            std::net::Ipv4Addr::LOCALHOST,
            tcp_busy_base + 2 * TEST_PORT_FALLBACK_STEP,
        ))
        .expect("bind TCP fallback slot 2 blocker");
        let tcp_allocator =
            TestPortRangeAllocator::new(tcp_busy_base, 37_900, TEST_PORT_RANGE_STRIDE);
        let (tcp_first_rpc, tcp_first_p2p) = tcp_allocator
            .reserve_live()
            .expect("live probe must skip TCP-busy fallback range");
        assert!(tcp_first_rpc >= tcp_busy_base + TEST_PORT_RANGE_STRIDE);
        assert_eq!(tcp_first_p2p, tcp_first_rpc + 1);
        drop(tcp_blocker);
        let (tcp_second_rpc, tcp_second_p2p) = tcp_allocator
            .reserve_live()
            .expect("allocator must advance monotonically after TCP blocker drops");
        assert!(tcp_second_rpc >= tcp_first_rpc + TEST_PORT_RANGE_STRIDE);
        assert_eq!(tcp_second_p2p, tcp_second_rpc + 1);

        let (udp_busy_base, _) = finder
            .reserve_live()
            .expect("find free base for UDP probe regression");
        let udp_blocker = UdpSocket::bind((
            std::net::Ipv4Addr::LOCALHOST,
            udp_busy_base + 1 + 3 * TEST_PORT_FALLBACK_STEP,
        ))
        .expect("bind UDP fallback slot 3 blocker");
        let udp_allocator =
            TestPortRangeAllocator::new(udp_busy_base, 37_900, TEST_PORT_RANGE_STRIDE);
        let (udp_first_rpc, udp_first_p2p) = udp_allocator
            .reserve_live()
            .expect("live probe must skip UDP-busy fallback range");
        assert!(udp_first_rpc >= udp_busy_base + TEST_PORT_RANGE_STRIDE);
        assert_eq!(udp_first_p2p, udp_first_rpc + 1);
        drop(udp_blocker);
        let (udp_second_rpc, udp_second_p2p) = udp_allocator
            .reserve_live()
            .expect("allocator must advance monotonically after UDP blocker drops");
        assert!(udp_second_rpc >= udp_first_rpc + TEST_PORT_RANGE_STRIDE);
        assert_eq!(udp_second_p2p, udp_second_rpc + 1);
    }

    #[cfg(unix)]
    fn bind_all_rpc_fallbacks(rpc_port: u16) -> Vec<TcpListener> {
        (0..5u16)
            .map(|i| {
                TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, rpc_port + i * 10))
                    .expect("test RPC fallback port must be bindable")
            })
            .collect()
    }

    #[cfg(unix)]
    fn recoverable_crash_fixture(
        label: &str,
        rpc_port: u16,
        p2p_port: u16,
    ) -> (PathBuf, String, NodeManager, ManagedLaunchPlan) {
        use std::os::unix::fs::PermissionsExt as _;

        let root = resource_test_dir(label);
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let binary = root.join("arc-node-recoverable-fixture");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        let omit_flags = root.join("omit-flags");
        let script = format!(
            "#!/bin/sh\nif [ \"${{1-}}\" = --help ]; then\n  if [ -f \"{}\" ]; then\n    exit 0\n  fi\n  printf '%s\\n' '--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery'\n  exit 0\nfi\ndata_dir=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --data-dir ]; then data_dir=\"$2\"; shift 2; else shift; fi\ndone\nstarts=0\nif [ -f \"$data_dir/crash-retry-fixture-starts\" ]; then starts=$(cat \"$data_dir/crash-retry-fixture-starts\"); fi\nstarts=$((starts + 1))\nprintf '%s' \"$starts\" > \"$data_dir/crash-retry-fixture-starts\"\nprintf '%s' \"$starts\" > \"$data_dir/crash-retry-fixture-started\"\nwhile [ ! -f \"$data_dir/.arc-desktop-control/request\" ] || [ ! -f \"$data_dir/crash-retry-fixture-ack-done\" ]; do sleep 0.01; done\nrm -f \"$data_dir/.arc-desktop-control/request\" \"$data_dir/crash-retry-fixture-ack-done\"\nexit 0\n",
            omit_flags.display()
        );
        std::fs::write(&binary, script.as_bytes()).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let config = NodeConfig {
            role: "observer".into(),
            model_path: None,
            data_dir: configured.clone(),
            rpc_port,
            p2p_port,
            worker_threads: None,
            ..NodeConfig::default()
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };
        let plan =
            ManagedLaunchPlan::capture(&config, &validator_key, &binary, &resources).unwrap();
        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        manager.update_lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        manager.update_restart_plan = Some(plan.clone());
        manager.update_restart_was_desired = true;
        (root, configured, manager, plan)
    }

    #[cfg(unix)]
    fn spawn_recovery_ack_task(
        configured: &str,
        plan: &ManagedLaunchPlan,
        bind_ports_before_ack: Option<u16>,
    ) -> tokio::task::JoinHandle<Vec<TcpListener>> {
        let data_path = PathBuf::from(configured);
        let ack_done = data_path.join("crash-retry-fixture-ack-done");
        let _ = std::fs::remove_file(&ack_done);
        let binary_path = plan.binary.path.clone();
        let genesis_path = plan.genesis.path.clone();
        let request = data_path
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(DESKTOP_SHUTDOWN_REQUEST_FILE_NAME);
        tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !request.is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("recovery stop must publish its authenticated request");
            let mut control = prepare_desktop_shutdown_control(&data_path).unwrap();
            control
                .bind_receipt_identity(&binary_path, &genesis_path)
                .unwrap();
            let token = control.token_bytes().unwrap();
            let nonce = control.receipt_nonce.unwrap();
            let executable = control.receipt_executable.clone().unwrap();
            let genesis = control.receipt_genesis.clone().unwrap();
            arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
                &control.data_dir,
                &token,
                &nonce,
                &executable,
                &genesis,
            )
            .unwrap();
            let held_listeners = bind_ports_before_ack
                .map(bind_all_rpc_fallbacks)
                .unwrap_or_default();
            std::fs::write(&ack_done, b"acknowledged").unwrap();
            held_listeners
        })
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recoverable_spawn_failure_retains_plan_receipt_and_backoff_through_observer_recovery()
    {
        let (rpc_port, p2p_port) = reserve_test_port_range();
        let (root, configured, mut manager, plan) =
            recoverable_crash_fixture("recoverable-spawn-backoff", rpc_port, p2p_port);
        manager.abort_update_relaunch().await.unwrap();
        wait_for_crash_fixture_start(&configured, 1).await;
        manager.set_crash_autostart_enabled(true);

        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 1);
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        for expected_fast in 2..=MAX_CRASH_RESTARTS {
            manager
                .test_spawn_outcomes
                .push_back(Err(std::io::ErrorKind::WouldBlock));
            manager.crash_restart_policy.retry_at = Some(Instant::now());
            manager.supervise_managed_node().await;
            assert!(manager.child.is_none());
            assert!(manager.desired_running);
            assert!(manager.lifecycle_lock.is_some());
            assert_eq!(
                manager.active_launch_plan.as_ref().unwrap().binary.path,
                plan.binary.path
            );
            assert!(acquire_managed_lifecycle_lock(&configured).is_err());
            assert_eq!(
                manager.crash_restart_policy.restarts_attempted,
                expected_fast
            );
            assert!(manager.crash_restart_policy.retry_at.is_some());
            assert!(!manager.slow_crash_wait_pending());
            assert!(managed_shutdown_recovery_required(&configured).unwrap());
            assert_eq!(fixture_launches(&configured), "1");
        }

        manager
            .test_spawn_outcomes
            .push_back(Err(std::io::ErrorKind::WouldBlock));
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(manager.desired_running);
        assert!(manager.slow_crash_wait_pending());
        assert!(manager.crash_retry_in_secs().is_some());
        assert!(manager.ordinary_update_boundary_is_fenced());
        assert!(manager.lifecycle_lock.is_some());
        assert!(managed_shutdown_recovery_required(&configured).unwrap());
        assert_eq!(fixture_launches(&configured), "1");

        let ack_task = spawn_recovery_ack_task(&configured, &plan, None);
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        ack_task.await.unwrap();
        wait_for_crash_fixture_start(&configured, 3).await;
        assert!(manager.pid().is_some());
        assert!(manager.desired_running);
        assert!(acquire_managed_lifecycle_lock(&configured).is_err());

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.clear_desired_running();
        manager.shutdown_control = None;
        manager.lifecycle_lock = None;
        manager.active_launch_plan = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recoverable_port_exhaustion_retains_plan_and_recovers_when_ports_free() {
        let (rpc_port, p2p_port) = reserve_test_port_range();
        let (root, configured, mut manager, plan) =
            recoverable_crash_fixture("recoverable-port-exhaustion", rpc_port, p2p_port);
        manager.abort_update_relaunch().await.unwrap();
        wait_for_crash_fixture_start(&configured, 1).await;
        manager.set_crash_autostart_enabled(true);

        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 1);

        let busy_listeners = bind_all_rpc_fallbacks(rpc_port);
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(manager.desired_running);
        assert!(manager.lifecycle_lock.is_some());
        assert_eq!(
            manager.active_launch_plan.as_ref().unwrap().binary.path,
            plan.binary.path
        );
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 2);
        assert!(manager.crash_restart_policy.retry_at.is_some());
        assert!(managed_shutdown_recovery_required(&configured).unwrap());
        assert_eq!(fixture_launches(&configured), "1");
        assert!(manager
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("all busy across 5 fallbacks")));

        drop(busy_listeners);
        let ack_task = spawn_recovery_ack_task(&configured, &plan, None);
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        ack_task.await.unwrap();
        wait_for_crash_fixture_start(&configured, 3).await;
        assert!(manager.pid().is_some());
        assert!(manager.desired_running);

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.clear_desired_running();
        manager.shutdown_control = None;
        manager.lifecycle_lock = None;
        manager.active_launch_plan = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn post_observer_recovery_spawn_and_port_failures_retain_plan_and_lease() {
        let (rpc_port, p2p_port) = reserve_test_port_range();
        let (root, configured, mut manager, plan) =
            recoverable_crash_fixture("post-recovery-recoverable-failures", rpc_port, p2p_port);
        manager.abort_update_relaunch().await.unwrap();
        wait_for_crash_fixture_start(&configured, 1).await;
        manager.set_crash_autostart_enabled(true);

        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 1);

        manager.test_spawn_outcomes.push_back(Ok(()));
        manager
            .test_spawn_outcomes
            .push_back(Err(std::io::ErrorKind::WouldBlock));
        let ack_task = spawn_recovery_ack_task(&configured, &plan, None);
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        ack_task.await.unwrap();
        assert!(manager.child.is_none());
        assert!(manager.desired_running);
        assert!(manager.lifecycle_lock.is_some());
        assert!(acquire_managed_lifecycle_lock(&configured).is_err());
        assert_eq!(
            manager.active_launch_plan.as_ref().unwrap().binary.path,
            plan.binary.path
        );
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 2);
        assert!(manager.crash_restart_policy.retry_at.is_some());
        assert!(
            managed_shutdown_recovery_required(&configured).unwrap(),
            "post-recovery spawn failure after arming the receipt must require observer recovery again"
        );
        assert_eq!(fixture_launches(&configured), "2");

        let ack_task = spawn_recovery_ack_task(&configured, &plan, Some(rpc_port));
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        let busy_listeners = ack_task.await.unwrap();
        assert!(manager.child.is_none());
        assert!(manager.desired_running);
        assert!(manager.lifecycle_lock.is_some());
        assert!(acquire_managed_lifecycle_lock(&configured).is_err());
        assert_eq!(
            manager.active_launch_plan.as_ref().unwrap().binary.path,
            plan.binary.path
        );
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 3);
        assert!(manager.crash_restart_policy.retry_at.is_some());
        assert!(
            !managed_shutdown_recovery_required(&configured).unwrap(),
            "post-recovery port exhaustion occurs before arming a new receipt"
        );
        assert_eq!(fixture_launches(&configured), "3");

        drop(busy_listeners);
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        wait_for_crash_fixture_start(&configured, 4).await;
        assert!(manager.pid().is_some());
        assert!(manager.desired_running);
        assert!(acquire_managed_lifecycle_lock(&configured).is_err());

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.clear_desired_running();
        manager.shutdown_control = None;
        manager.lifecycle_lock = None;
        manager.active_launch_plan = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recoverable_pre_spawn_failures_still_stop_after_five_attempts_when_autostart_is_off() {
        let (rpc_port, p2p_port) = reserve_test_port_range();
        let (root, configured, mut manager, _plan) =
            recoverable_crash_fixture("recoverable-autostart-off-cap", rpc_port, p2p_port);
        manager.abort_update_relaunch().await.unwrap();
        wait_for_crash_fixture_start(&configured, 1).await;
        manager.set_crash_autostart_enabled(false);

        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert_eq!(manager.crash_restart_policy.restarts_attempted, 1);

        for expected in 2..=MAX_CRASH_RESTARTS {
            manager
                .test_spawn_outcomes
                .push_back(Err(std::io::ErrorKind::WouldBlock));
            manager.crash_restart_policy.retry_at = Some(Instant::now());
            manager.supervise_managed_node().await;
            assert!(manager.desired_running);
            assert!(manager.lifecycle_lock.is_some());
            assert!(manager.active_launch_plan.is_some());
            assert_eq!(manager.crash_restart_policy.restarts_attempted, expected);
            assert!(!manager.slow_crash_wait_pending());
        }

        manager
            .test_spawn_outcomes
            .push_back(Err(std::io::ErrorKind::WouldBlock));
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert!(!manager.desired_running);
        assert!(manager.lifecycle_lock.is_none());
        assert!(manager.active_launch_plan.is_none());
        assert!(manager.crash_restart_policy.retry_at.is_none());
        assert!(manager
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("exhausted")));
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fatal_receipt_and_missing_flag_errors_still_stop_crash_restart_even_with_autostart() {
        let (rpc_port, p2p_port) = reserve_test_port_range();
        let (root_a, configured_a, mut manager_a, _plan_a) =
            recoverable_crash_fixture("fatal-receipt-corrupt", rpc_port, p2p_port);
        manager_a.abort_update_relaunch().await.unwrap();
        wait_for_crash_fixture_start(&configured_a, 1).await;
        manager_a.set_crash_autostart_enabled(true);
        let child_a = manager_a.child.as_mut().unwrap();
        child_a.start_kill().unwrap();
        child_a.wait().await.unwrap();
        manager_a.supervise_managed_node().await;
        let receipt_path = Path::new(&configured_a)
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_RECEIPT_FILE_NAME);
        std::fs::remove_file(&receipt_path).unwrap();
        std::fs::create_dir(&receipt_path).unwrap();

        manager_a.crash_restart_policy.retry_at = Some(Instant::now());
        manager_a.supervise_managed_node().await;
        assert!(manager_a.child.is_none());
        assert!(!manager_a.desired_running);
        assert!(manager_a.lifecycle_lock.is_none());
        assert!(manager_a.active_launch_plan.is_none());
        assert!(manager_a.crash_restart_policy.retry_at.is_none());
        assert!(manager_a
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash.message.contains("automatic crash recovery stopped")));
        drop(manager_a);
        std::fs::remove_dir_all(root_a).unwrap();

        let (rpc_port_b, p2p_port_b) = reserve_test_port_range();
        let (root_b, _configured_b, mut manager_b, plan_b) =
            recoverable_crash_fixture("fatal-missing-flag", rpc_port_b, p2p_port_b);
        std::fs::write(root_b.join("omit-flags"), b"omit").unwrap();
        let lock_b = manager_b.update_lifecycle_lock.take().unwrap();
        manager_b.update_restart_plan = None;
        manager_b.update_restart_was_desired = false;
        manager_b.lifecycle_lock = Some(lock_b);
        manager_b.active_launch_plan = Some(plan_b);
        manager_b.desired_running = true;
        manager_b.set_crash_autostart_enabled(true);
        manager_b
            .crash_restart_policy
            .schedule_after_crash(Instant::now());
        manager_b.crash_restart_policy.retry_at = Some(Instant::now());
        manager_b.supervise_managed_node().await;
        assert!(manager_b.child.is_none());
        assert!(!manager_b.desired_running);
        assert!(manager_b.lifecycle_lock.is_none());
        assert!(manager_b.active_launch_plan.is_none());
        assert!(manager_b.crash_restart_policy.retry_at.is_none());
        assert!(manager_b
            .crash_info
            .lock()
            .await
            .as_ref()
            .is_some_and(|crash| crash
                .message
                .contains("cannot load the persistent desktop identity")));
        drop(manager_b);
        std::fs::remove_dir_all(root_b).unwrap();
    }

    #[test]
    fn process_spawn_error_classifier_allows_only_explicit_transient_failures() {
        for kind in [
            std::io::ErrorKind::WouldBlock,
            std::io::ErrorKind::Interrupted,
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::OutOfMemory,
            std::io::ErrorKind::ResourceBusy,
            std::io::ErrorKind::ExecutableFileBusy,
        ] {
            let error = std::io::Error::new(kind, "transient spawn error");
            assert!(is_transient_process_spawn_error(&error), "{kind:?}");
        }
        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::InvalidInput,
            std::io::ErrorKind::PermissionDenied,
            std::io::ErrorKind::AlreadyExists,
            std::io::ErrorKind::Other,
        ] {
            let error = std::io::Error::new(kind, "permanent spawn error");
            assert!(!is_transient_process_spawn_error(&error), "{kind:?}");
        }
        assert!(is_transient_windows_spawn_raw_os_error(32));
        assert!(is_transient_windows_spawn_raw_os_error(33));
        assert!(!is_transient_windows_spawn_raw_os_error(5));
        assert!(!is_transient_windows_spawn_raw_os_error(2));
        assert!(!is_transient_windows_spawn_raw_os_error(193));

        #[cfg(unix)]
        {
            for code in [
                libc::EAGAIN,
                libc::EINTR,
                libc::ENOMEM,
                libc::EBUSY,
                libc::ETXTBSY,
            ] {
                let error = std::io::Error::from_raw_os_error(code);
                assert!(is_transient_process_spawn_error(&error), "errno {code}");
            }
            for code in [
                libc::ENOENT,
                libc::EINVAL,
                libc::EACCES,
                libc::EPERM,
                libc::ENOEXEC,
            ] {
                let error = std::io::Error::from_raw_os_error(code);
                assert!(!is_transient_process_spawn_error(&error), "errno {code}");
            }
        }

        #[cfg(windows)]
        {
            assert!(is_transient_process_spawn_error(
                &std::io::Error::from_raw_os_error(32)
            ));
            assert!(is_transient_process_spawn_error(
                &std::io::Error::from_raw_os_error(33)
            ));
            assert!(!is_transient_process_spawn_error(
                &std::io::Error::from_raw_os_error(5)
            ));
            assert!(!is_transient_process_spawn_error(
                &std::io::Error::from_raw_os_error(193)
            ));
        }
    }

    #[tokio::test]
    async fn is_idle_for_startup_retry_rejects_live_recovery_lease_and_update_states() {
        let root = resource_test_dir("idle-for-startup-retry");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();

        let mut manager = NodeManager::new();
        manager.configure_managed_data_dir(&configured).unwrap();
        assert!(manager.is_idle_for_startup_retry());

        manager.enter_fast_crash_recovery_for_test(&configured);
        assert!(!manager.is_idle_for_startup_retry());
        manager.clear_desired_running();
        assert!(!manager.is_idle_for_startup_retry());
        manager.lifecycle_lock = None;
        assert!(manager.is_idle_for_startup_retry());

        manager.enter_slow_crash_wait_for_test(&configured);
        assert!(!manager.is_idle_for_startup_retry());
        manager.cancel_slow_crash_retry();
        assert!(manager.is_idle_for_startup_retry());

        manager.retain_lifecycle_lock_for_test(&configured);
        assert!(!manager.is_idle_for_startup_retry());
        manager.lifecycle_lock = None;
        assert!(manager.is_idle_for_startup_retry());

        manager.prepare_fenced_update_relaunch().unwrap();
        assert!(!manager.is_idle_for_startup_retry());
        manager.abort_update_relaunch().await.unwrap();
        assert!(manager.is_idle_for_startup_retry());

        manager
            .stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!manager.is_idle_for_startup_retry());
        manager
            .stopping
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(manager.is_idle_for_startup_retry());

        manager.active_recovery_launch = true;
        assert!(!manager.is_idle_for_startup_retry());
        manager.active_recovery_launch = false;
        assert!(manager.is_idle_for_startup_retry());

        manager.update_handoff_started = true;
        assert!(!manager.is_idle_for_startup_retry());
        manager.update_handoff_started = false;
        assert!(manager.is_idle_for_startup_retry());

        manager.update_restart_was_desired = true;
        assert!(!manager.is_idle_for_startup_retry());
        manager.update_restart_was_desired = false;
        assert!(manager.is_idle_for_startup_retry());

        manager.auto_quiescence = Some(arc_crypto::secret_file::DesktopWorkerQuiescenceRequest {
            pid: 1,
            receipt_nonce: [1u8; 32],
            request_id: [2u8; 32],
            action: arc_crypto::secret_file::DesktopWorkerQuiescenceAction::Quiesce,
            timeout_ms: 1_000,
            lease_deadline_unix_ms: 1_000,
        });
        assert!(!manager.is_idle_for_startup_retry());
        manager.auto_quiescence = None;
        assert!(manager.is_idle_for_startup_retry());

        manager.update_suspended_crash_retry = Some(SuspendedCrashRetry {
            plan: None,
            policy: CrashRestartPolicy::default(),
        });
        assert!(!manager.is_idle_for_startup_retry());
        manager.update_suspended_crash_retry = None;
        assert!(manager.is_idle_for_startup_retry());

        manager.attach_live_child_for_test();
        assert!(!manager.is_idle_for_startup_retry());
        manager.kill_test_child().await;
        assert!(manager.is_idle_for_startup_retry());

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fatal_process_spawn_errors_stop_crash_restart_immediately_even_with_autostart() {
        for (label, kind) in [
            ("fatal-spawn-not-found", std::io::ErrorKind::NotFound),
            (
                "fatal-spawn-permission-denied",
                std::io::ErrorKind::PermissionDenied,
            ),
            (
                "fatal-spawn-invalid-input",
                std::io::ErrorKind::InvalidInput,
            ),
        ] {
            let (rpc_port, p2p_port) = reserve_test_port_range();
            let (root, configured, mut manager, _plan) =
                recoverable_crash_fixture(label, rpc_port, p2p_port);
            manager.abort_update_relaunch().await.unwrap();
            wait_for_crash_fixture_start(&configured, 1).await;
            manager.set_crash_autostart_enabled(true);

            let child = manager.child.as_mut().unwrap();
            child.start_kill().unwrap();
            child.wait().await.unwrap();
            manager.supervise_managed_node().await;
            assert_eq!(manager.crash_restart_policy.restarts_attempted, 1);

            manager.test_spawn_outcomes.push_back(Err(kind));
            manager.crash_restart_policy.retry_at = Some(Instant::now());
            manager.supervise_managed_node().await;

            assert!(manager.child.is_none(), "{label}");
            assert!(!manager.desired_running, "{label}");
            assert!(manager.lifecycle_lock.is_none(), "{label}");
            assert!(manager.active_launch_plan.is_none(), "{label}");
            assert!(manager.crash_restart_policy.retry_at.is_none(), "{label}");
            assert_eq!(
                manager.crash_restart_policy.restarts_attempted, 1,
                "{label} must fail closed immediately without rescheduling"
            );
            assert!(manager
                .crash_info
                .lock()
                .await
                .as_ref()
                .is_some_and(|crash| {
                    crash.message.contains("automatic crash recovery stopped")
                        && crash.message.contains("Failed to start arc-node")
                }));
            assert!(
                managed_shutdown_recovery_required(&configured).unwrap(),
                "{label} must leave the armed shutdown receipt intact"
            );

            drop(manager);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn intentional_stop_and_update_drain_clear_crash_restart_intent() {
        let root = resource_test_dir("intentional-stop-no-crash-retry");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let configured = root.join("data-v3").to_string_lossy().into_owned();
        let mut stopped = NodeManager::new();
        stopped.configure_managed_data_dir(&configured).unwrap();
        stopped.desired_running = true;
        stopped
            .crash_restart_policy
            .schedule_after_crash(Instant::now());
        stopped.stop().await.unwrap();
        assert!(!stopped.desired_running);
        assert!(stopped.crash_restart_policy.retry_at.is_none());
        stopped.supervise_managed_node().await;
        assert!(stopped.child.is_none());

        let mut updating = NodeManager::new();
        updating.configure_managed_data_dir(&configured).unwrap();
        updating.desired_running = false;
        updating
            .crash_restart_policy
            .schedule_after_crash(Instant::now());
        updating.prepare_update_relaunch().await.unwrap();
        assert!(!updating.desired_running);
        assert!(updating.crash_restart_policy.retry_at.is_none());
        updating.supervise_managed_node().await;
        assert!(updating.child.is_none());
        updating.abort_update_relaunch().await.unwrap();
        drop(stopped);
        drop(updating);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_download_abort_retains_fence_when_exact_resume_identity_changed() {
        let (root, configured, mut manager, plan) =
            updater_resume_fixture("updater-resume-failure");
        std::fs::write(&plan.binary.path, b"tampered while download was in flight").unwrap();

        let error = manager
            .abort_update_relaunch()
            .await
            .expect_err("changed executable must block automatic resume");
        let detail = error.to_string();
        assert!(detail.contains("node remains stopped"), "{detail}");
        assert!(detail.contains("manual restart is required"), "{detail}");
        assert!(manager.child.is_none());
        assert!(manager.lifecycle_lock.is_none());
        assert!(manager.update_lifecycle_lock.is_some());
        assert!(manager.update_restart_plan.is_some());
        assert!(
            acquire_managed_lifecycle_lock(&configured).is_err(),
            "resume failure must retain the updater lifecycle fence"
        );

        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn local_mutation_guard_spans_exact_peer_cache_delete() {
        let root = resource_test_dir("peer-cache-mutation-window");
        arc_crypto::secret_file::secure_private_directory_tree(&root).unwrap();
        let data = root.join("data-v3");
        let configured = data.to_string_lossy().into_owned();
        let peers = data.join("known_peers.json");
        let mut reset_gui = NodeManager::new();
        reset_gui.configure_managed_data_dir(&configured).unwrap();

        let lifecycle_lock = reset_gui.stop_for_local_mutation().await.unwrap();
        std::fs::write(&peers, b"[]\n").unwrap();
        assert!(
            acquire_managed_lifecycle_lock(&configured).is_err(),
            "a competing GUI must stay fenced before the peer-cache mutation"
        );
        std::fs::remove_file(&peers).unwrap();
        assert!(
            acquire_managed_lifecycle_lock(&configured).is_err(),
            "the same lifecycle guard must remain held after the exact delete and until restart/start accepts it"
        );
        drop(lifecycle_lock);
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stable_network_directory_symlink_is_rejected_without_external_write() {
        use std::os::unix::fs::symlink;

        let root = resource_test_dir("stable-network-symlink");
        let data = root.join("data-v3");
        let outside = root.join("outside");
        let bundle = root.join("bundle");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&bundle).unwrap();
        let lifecycle_lock = acquire_managed_lifecycle_lock(&data.to_string_lossy()).unwrap();
        symlink(&outside, data.join(DESKTOP_NETWORK_IDENTITY_DIR_NAME)).unwrap();
        let seeds = bundle.join("testnet-seeds.txt");
        let genesis = bundle.join("genesis.toml");
        std::fs::write(&seeds, b"seed\n").unwrap();
        std::fs::write(&genesis, b"[chain]\n").unwrap();
        assert!(materialize_stable_testnet_resources(
            &data,
            &TestnetResources {
                seeds_file: Some(seeds),
                genesis_file: Some(genesis),
            },
            &lifecycle_lock,
        )
        .is_err());
        assert!(!outside.join(DESKTOP_STABLE_GENESIS_FILE_NAME).exists());
        drop(lifecycle_lock);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_testnet_resource_fails_closed() {
        use std::os::unix::fs::symlink;

        let dir = resource_test_dir("symlink");
        std::fs::create_dir_all(&dir).unwrap();
        let actual_seeds = dir.join("actual-seeds.txt");
        let seeds_link = dir.join("testnet-seeds.txt");
        let genesis = dir.join("genesis.toml");
        std::fs::write(&actual_seeds, "127.0.0.1:9000\n").unwrap();
        symlink(&actual_seeds, &seeds_link).unwrap();
        std::fs::write(&genesis, "chain_id = \"arc-testnet\"\n").unwrap();
        let resources = TestnetResources {
            seeds_file: Some(seeds_link),
            genesis_file: Some(genesis),
        };

        let error = required_testnet_resources(&resources).unwrap_err();
        assert!(error.to_string().contains("not a regular file"));

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn managed_binary_is_under_home_bin() {
        let p = managed_binary_path();
        let s = p.to_string_lossy();
        assert!(s.contains(".arc"), "path should contain .arc: {s}");
        assert!(s.ends_with("arc-node") || s.ends_with("arc-node.exe"));
    }

    #[test]
    fn resolve_data_dir_expands_tilde() {
        let p = resolve_data_dir("~/foo");
        assert!(!p.starts_with("~"));
    }

    #[test]
    fn port_pair_probes_fallback() {
        let preferred_rpc = 31_000;
        let preferred_p2p = 31_001;
        let mut rpc_probes = Vec::new();
        let mut p2p_probes = Vec::new();
        let result = choose_port_pair_with_probes(
            preferred_rpc,
            preferred_p2p,
            |port| {
                rpc_probes.push(port);
                port != preferred_rpc
            },
            |port| {
                p2p_probes.push(port);
                true
            },
        )
        .expect("the deterministic fallback probe should find its second pair");
        assert_eq!(result, (preferred_rpc + 10, preferred_p2p + 10));
        assert_eq!(rpc_probes, [preferred_rpc, preferred_rpc + 10]);
        assert_eq!(p2p_probes, [preferred_p2p + 10]);
    }

    #[test]
    fn p2p_probe_is_udp_not_tcp() {
        let (udp, busy_udp) = (0..128)
            .find_map(|_| {
                let tcp = TcpListener::bind("127.0.0.1:0").ok()?;
                let addr = tcp.local_addr().ok()?;
                let udp = UdpSocket::bind(addr).ok()?;
                drop(tcp);
                tcp_available(addr.port()).then_some((udp, addr.port()))
            })
            .expect("should find a UDP-held port that remains TCP-available");
        assert_eq!(udp.local_addr().unwrap().port(), busy_udp);
        assert!(!udp_available(busy_udp), "held UDP port must read as busy");
    }

    #[test]
    fn choose_port_pair_skips_udp_busy_p2p() {
        let preferred_rpc = 32_000;
        let preferred_p2p = 32_001;
        let mut rpc_probes = Vec::new();
        let mut p2p_probes = Vec::new();
        let selected = choose_port_pair_with_probes(
            preferred_rpc,
            preferred_p2p,
            |port| {
                rpc_probes.push(port);
                true
            },
            |port| {
                p2p_probes.push(port);
                port != preferred_p2p
            },
        );
        assert_eq!(
            selected.unwrap(),
            (preferred_rpc + 10, preferred_p2p + 10),
            "must not hand back a UDP-busy p2p port"
        );
        assert_eq!(rpc_probes, [preferred_rpc, preferred_rpc + 10]);
        assert_eq!(p2p_probes, [preferred_p2p, preferred_p2p + 10]);
    }

    #[test]
    fn flag_probe_requires_whole_token_match() {
        assert!(!binary_supports_flag(
            Path::new("/nonexistent/arc-node"),
            "--threads"
        ));
    }

    #[cfg(unix)]
    #[test]
    fn flag_probe_cache_tracks_same_path_binary_replacement() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = resource_test_dir("flag-cache-replacement");
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("arc-node");
        let flag = "--desktop-shutdown-token-file";
        let old_help = format!("#!/bin/sh\nprintf '%s\\n' '{}'\n", "x".repeat(flag.len()));
        let new_help = format!("#!/bin/sh\nprintf '%s\\n' '{flag}'\n");
        assert_eq!(old_help.len(), new_help.len());
        std::fs::write(&binary, old_help).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!binary_supports_flag(&binary, flag));

        let replacement = dir.join("arc-node.new");
        std::fs::write(&replacement, new_help).unwrap();
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::rename(&replacement, &binary).unwrap();
        assert!(binary_supports_flag(&binary, flag));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn production_community_origins_are_six_distinct_https_origins() {
        let unique: std::collections::HashSet<_> = crate::rpc_client::PRODUCTION_RPC_ORIGINS
            .into_iter()
            .collect();
        assert_eq!(unique.len(), 6);
        for origin in unique {
            let host = origin.strip_prefix("https://").unwrap();
            assert!(!origin.contains(":9090"));
            assert!(!host.contains('/'));
            let ip: std::net::Ipv4Addr = host.parse().expect("origin host must be literal IPv4");
            let octets = ip.octets();
            assert!(
                !ip.is_private()
                    && !ip.is_loopback()
                    && !ip.is_link_local()
                    && !ip.is_unspecified()
                    && !ip.is_broadcast()
                    && !ip.is_multicast()
                    && !ip.is_documentation()
                    && octets[0] != 0
                    && octets[0] < 240
                    && !(octets[0] == 100 && (64..=127).contains(&octets[1]))
                    && !(octets[0] == 198 && (18..=19).contains(&octets[1])),
                "origin must be a public IPv4 literal: {ip}"
            );
        }
    }

    #[test]
    fn data_dir_lands_under_home_not_cwd() {
        let p = resolve_data_dir("~/.arc");
        assert!(p.is_absolute() || p.starts_with(paths::home_dir()));
        assert!(!p.starts_with("./"));
    }

    #[test]
    fn desktop_stop_budget_matches_the_managed_node_durability_window() {
        assert_eq!(GRACEFUL_STOP_TIMEOUT_SECS, 4_420);
        assert_eq!(GRACEFUL_STOP_TIMEOUT, Duration::from_secs(4_420));
    }

    #[test]
    fn desktop_shutdown_request_uses_a_persistent_private_file_capability() {
        let dir = resource_test_dir("shutdown-capability");
        std::fs::create_dir_all(&dir).unwrap();
        let (control, _genesis) =
            receipt_control_for_executable(&dir, &std::env::current_exe().unwrap());
        assert_eq!(
            control.token_file.file_name().unwrap(),
            DESKTOP_SHUTDOWN_TOKEN_FILE_NAME
        );
        assert_eq!(hex::decode(control.token.as_str()).unwrap().len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&control.token_file)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o077,
                0
            );
        }

        write_desktop_shutdown_request(&control, 4_242).unwrap();
        write_desktop_shutdown_request(&control, 4_242).unwrap();
        let request = read_private_shutdown_request(&control.request_file).unwrap();
        assert_eq!(
            request.as_str(),
            format!(
                "{DESKTOP_SHUTDOWN_REQUEST_SCHEMA}\npid=4242\ntoken={}\nnonce={}\n",
                control.token.as_str(),
                hex::encode(control.receipt_nonce.unwrap()),
            )
        );

        let command = vec![
            std::ffi::OsString::from("arc-node"),
            std::ffi::OsString::from("--data-dir"),
            dir.canonicalize().unwrap().into_os_string(),
            std::ffi::OsString::from("--desktop-shutdown-token-file"),
            control.token_file.clone().into_os_string(),
        ];
        let recovered = desktop_shutdown_control_from_command(&command)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.request_file, control.request_file);
        assert_eq!(recovered.token.as_str(), control.token.as_str());

        let _ = prepare_desktop_shutdown_control(&dir).unwrap();
        assert!(control.request_file.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn detached_shutdown_requires_exact_data_dir_bound_control_argv() {
        let dir = resource_test_dir("shutdown-command-binding");
        let other = resource_test_dir("shutdown-command-other");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let control = prepare_desktop_shutdown_control(&dir).unwrap();

        let manual = vec![
            std::ffi::OsString::from("arc-node"),
            std::ffi::OsString::from("--data-dir"),
            dir.canonicalize().unwrap().into_os_string(),
        ];
        assert!(desktop_shutdown_control_from_command(&manual)
            .unwrap()
            .is_none());

        let mismatched = vec![
            std::ffi::OsString::from("arc-node"),
            std::ffi::OsString::from("--data-dir"),
            other.canonicalize().unwrap().into_os_string(),
            std::ffi::OsString::from("--desktop-shutdown-token-file"),
            control.token_file.clone().into_os_string(),
        ];
        assert!(desktop_shutdown_control_from_command(&mismatched).is_err());

        let exact = vec![
            std::ffi::OsString::from("arc-node"),
            std::ffi::OsString::from("--data-dir"),
            dir.canonicalize().unwrap().into_os_string(),
            std::ffi::OsString::from("--desktop-shutdown-token-file"),
            control.token_file.clone().into_os_string(),
        ];
        assert!(desktop_shutdown_control_from_command(&exact)
            .unwrap()
            .is_some());
        let nested = dir.join("path-form-fixture");
        std::fs::create_dir(&nested).unwrap();
        let noncanonical_data = nested.join("..");
        let path_form = vec![
            std::ffi::OsString::from("arc-node"),
            std::ffi::OsString::from("--data-dir"),
            noncanonical_data.into_os_string(),
            std::ffi::OsString::from("--desktop-shutdown-token-file"),
            control.token_file.clone().into_os_string(),
        ];
        assert!(
            desktop_shutdown_control_from_command(&path_form)
                .unwrap()
                .is_some(),
            "normal/noncanonical data argv and canonical token argv must recover one control"
        );
        let mut duplicate_data = exact.clone();
        duplicate_data.extend([
            std::ffi::OsString::from("--data-dir"),
            dir.canonicalize().unwrap().into_os_string(),
        ]);
        assert!(desktop_shutdown_control_from_command(&duplicate_data).is_err());
        let mut duplicate_token = exact.clone();
        duplicate_token.extend([
            std::ffi::OsString::from("--desktop-shutdown-token-file"),
            control.token_file.clone().into_os_string(),
        ]);
        assert!(desktop_shutdown_control_from_command(&duplicate_token).is_err());
        std::fs::remove_file(&control.token_file).unwrap();
        assert!(
            desktop_shutdown_control_from_command(&exact).is_err(),
            "an exact managed argv with a deleted token must block Stop/update"
        );
        let mut corrupt = arc_crypto::secret_file::create_new_private(&control.token_file).unwrap();
        corrupt.write_all(b"not-a-token\n").unwrap();
        corrupt.sync_all().unwrap();
        drop(corrupt);
        assert!(
            desktop_shutdown_control_from_command(&exact).is_err(),
            "an exact managed argv with a corrupt token must block Stop/update"
        );
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn tokenless_legacy_migration_requires_the_exact_desktop_argv_grammar() {
        let dir = resource_test_dir("legacy-argv");
        let data = dir.join("legacy-v07-data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("state.wal"), b"preserved-v07-state").unwrap();
        let seeds = dir.join("testnet-seeds.txt");
        let genesis = dir.join("genesis.toml");
        std::fs::write(&seeds, "127.0.0.1:9000\n").unwrap();
        std::fs::write(&genesis, "chain_id='arc-testnet'\n").unwrap();
        let validator_seed = "test recovery phrase stays private";
        let old_config = NodeConfig {
            data_dir: data.to_string_lossy().into_owned(),
            ..NodeConfig::default()
        };
        let mut store = crate::store::Store {
            identity: Some(crate::types::Identity {
                address: "11".repeat(32),
                public_key: format!("0x{}", "22".repeat(32)),
                seed_phrase: validator_seed.to_string(),
                created_at: 1,
            }),
            config: Some(old_config),
            data_migration_notice: None,
            previous_install_notice: None,
        };
        let notice = store
            .protect_legacy_v07_data()
            .unwrap()
            .expect("first v0.8 launch fences the v0.7 WAL");
        let migrated_config = store.config.as_ref().unwrap();
        let resources = TestnetResources {
            seeds_file: Some(seeds.clone()),
            genesis_file: Some(genesis.clone()),
        };
        let mut manager = NodeManager::new();
        manager
            .configure_legacy_windows_stop_context(
                migrated_config,
                &notice,
                Zeroizing::new(validator_seed.to_string()),
                &resources,
            )
            .expect("legacy proof does not depend on a first-launch v0.8 keyfile");
        assert!(!dir.join("identity/validator-key.json").exists());
        let context = manager.legacy_windows_stop_context.as_ref().unwrap();

        let exact = vec![
            "arc-node.exe".into(),
            "--rpc".into(),
            "127.0.0.1:9090".into(),
            "--p2p-port".into(),
            "9091".into(),
            "--data-dir".into(),
            data.clone().into_os_string(),
            "--validator-seed".into(),
            validator_seed.into(),
            "--eth-rpc-port".into(),
            "0".into(),
            "--seeds-file".into(),
            seeds.clone().into_os_string(),
            "--genesis".into(),
            genesis.clone().into_os_string(),
        ];
        assert!(legacy_windows_command_matches(&exact, None, context));
        let without_bundle_resources = vec![
            "arc-node.exe".into(),
            "--rpc".into(),
            "127.0.0.1:9090".into(),
            "--p2p-port".into(),
            "9091".into(),
            "--data-dir".into(),
            data.clone().into_os_string(),
            "--validator-seed".into(),
            validator_seed.into(),
            "--eth-rpc-port".into(),
            "0".into(),
        ];
        assert!(!legacy_windows_command_matches(
            &without_bundle_resources,
            None,
            context
        ));
        let mut one_sided_resources = without_bundle_resources.clone();
        one_sided_resources.extend(["--seeds-file".into(), seeds.clone().into_os_string()]);
        assert!(!legacy_windows_command_matches(
            &one_sided_resources,
            None,
            context
        ));

        for extra in [
            vec!["--archive".into()],
            vec!["--stake".into(), "0".into()],
            vec!["--data-dir".into(), data.clone().into_os_string()],
            vec!["--rpc".into(), "127.0.0.1:9090".into()],
            vec!["--genesis".into(), genesis.clone().into_os_string()],
            vec!["--validator-seed".into(), validator_seed.into()],
            vec!["--validator-key-file".into(), "missing.json".into()],
        ] {
            let mut near_miss = exact.clone();
            near_miss.extend(extra);
            assert!(!legacy_windows_command_matches(&near_miss, None, context));
        }
        let mut wrong_pair = exact.clone();
        *wrong_pair
            .iter_mut()
            .find(|value| *value == "9091")
            .unwrap() = "9101".into();
        assert!(!legacy_windows_command_matches(&wrong_pair, None, context));
        let mut wrong_seed = exact.clone();
        *wrong_seed
            .iter_mut()
            .find(|value| *value == validator_seed)
            .unwrap() = "different recovery phrase".into();
        assert!(!legacy_windows_command_matches(&wrong_seed, None, context));
        let attempted = manager.legacy_windows_stop_context.take();
        assert!(finish_legacy_reconciliation(
            &mut manager.legacy_windows_stop_context,
            attempted,
            Err(anyhow::anyhow!("simulated retained-handle refusal")),
        )
        .is_err());
        assert!(manager.legacy_windows_stop_context.is_some());

        let model = dir.join("legacy-worker.gguf");
        std::fs::write(&model, b"legacy worker fixture").unwrap();
        let mut worker_config = migrated_config.clone();
        worker_config.role = "worker".into();
        worker_config.model_path = Some(model.to_string_lossy().into_owned());
        let mut worker_manager = NodeManager::new();
        worker_manager
            .configure_legacy_windows_stop_context(
                &worker_config,
                &notice,
                Zeroizing::new(validator_seed.to_string()),
                &resources,
            )
            .unwrap();
        let worker_context = worker_manager.legacy_windows_stop_context.as_ref().unwrap();
        let mut worker_exact = exact.clone();
        let insertion = worker_exact.len();
        worker_exact.splice(
            insertion..insertion,
            [
                "--community-mode".into(),
                "--model".into(),
                model.into_os_string(),
            ],
        );
        assert!(legacy_windows_command_matches(
            &worker_exact,
            None,
            worker_context
        ));
        let mut current_origin_near_miss = worker_exact.clone();
        current_origin_near_miss.extend([
            "--community-rpc-url".into(),
            crate::rpc_client::PRODUCTION_RPC_ORIGINS[0].into(),
        ]);
        assert!(!legacy_windows_command_matches(
            &current_origin_near_miss,
            None,
            worker_context
        ));

        let attempted = worker_manager.legacy_windows_stop_context.take();
        assert!(attempted.is_some());
        let first = finish_legacy_reconciliation(
            &mut worker_manager.legacy_windows_stop_context,
            attempted,
            Ok(StopSummary {
                stopped: 1,
                forced: 1,
                gone_unproven: 0,
            }),
        )
        .unwrap();
        assert_eq!(first.stopped, 1);
        assert!(worker_manager.legacy_windows_stop_context.is_none());
        let second_attempt = worker_manager.legacy_windows_stop_context.take();
        let second = finish_legacy_reconciliation(
            &mut worker_manager.legacy_windows_stop_context,
            second_attempt,
            Ok(StopSummary::default()),
        )
        .unwrap();
        assert_eq!(second.stopped, 0);
        assert!(worker_manager.legacy_windows_stop_context.is_none());

        let old_cwd = dir.join("v07-old-cwd");
        let new_cwd = dir.join("v08-new-cwd");
        let relative_data = old_cwd.join(".arc");
        std::fs::create_dir_all(&relative_data).unwrap();
        std::fs::create_dir_all(&new_cwd).unwrap();
        std::fs::write(relative_data.join("state.wal"), b"relative v07 history").unwrap();
        let relative_config = NodeConfig::default();
        let relative_context = build_legacy_windows_stop_context(
            &relative_config,
            relative_data.canonicalize().unwrap(),
            Zeroizing::new(validator_seed.to_string()),
            &resources,
        )
        .unwrap();
        let relative_argv = vec![
            "arc-node.exe".into(),
            "--rpc".into(),
            "127.0.0.1:9090".into(),
            "--p2p-port".into(),
            "9091".into(),
            "--data-dir".into(),
            ".arc".into(),
            "--validator-seed".into(),
            validator_seed.into(),
            "--eth-rpc-port".into(),
            "0".into(),
            "--seeds-file".into(),
            seeds.into_os_string(),
            "--genesis".into(),
            genesis.into_os_string(),
        ];
        assert!(legacy_windows_command_matches(
            &relative_argv,
            Some(&old_cwd),
            &relative_context
        ));
        assert!(!legacy_windows_command_matches(
            &relative_argv,
            Some(&new_cwd),
            &relative_context
        ));
        let mut relative_store = crate::store::Store {
            identity: Some(crate::types::Identity {
                address: "55".repeat(32),
                public_key: format!("0x{}", "66".repeat(32)),
                seed_phrase: validator_seed.into(),
                created_at: 2,
            }),
            config: Some(relative_config),
            data_migration_notice: None,
            previous_install_notice: None,
        };
        let relative_notice = relative_store
            .protect_legacy_v07_data_at(&relative_data)
            .unwrap()
            .unwrap();
        assert_eq!(
            PathBuf::from(relative_notice.legacy_data_dir)
                .canonicalize()
                .unwrap(),
            relative_data.canonicalize().unwrap()
        );
        assert!(PathBuf::from(relative_notice.active_data_dir).starts_with(&relative_data));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_stop_preserves_a_live_owned_writer_and_control() {
        let dir = resource_test_dir("failed-stop-ownership");
        std::fs::create_dir_all(&dir).unwrap();
        let control = prepare_desktop_shutdown_control(&dir).unwrap();
        let child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .spawn()
            .expect("spawn disposable live child");
        let pid = child.id().unwrap();
        let mut manager = NodeManager::new();
        manager.started_at = Some(Instant::now());
        manager.restore_child_after_failed_stop(child, Some(control));
        assert_eq!(manager.pid(), Some(pid));
        assert!(manager.shutdown_control.is_some());
        assert!(
            manager.is_running(),
            "the command-level Start guard must observe the preserved owned writer"
        );

        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.child = None;
        manager.shutdown_control = None;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_pending_crash_retry_clears_cached_plan_and_lifecycle() {
        let (root, configured, mut manager, mut plan) =
            updater_resume_fixture("stopped-pending-crash-plan");
        manager.lifecycle_lock = manager.update_lifecycle_lock.take();
        manager.update_restart_plan = None;
        plan.compute_mode = ManagedComputeLaunchMode::FullIntegerWorker;
        manager.active_launch_plan = Some(plan);
        manager.desired_running = true;
        assert!(manager.has_pending_or_running_compute());
        manager.stop().await.unwrap();
        assert!(!manager.has_pending_or_running_compute());
        assert!(manager.active_launch_plan.is_none());
        assert!(manager.lifecycle_lock.is_none());
        drop(acquire_managed_lifecycle_lock(&configured).unwrap());
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compute_opt_out_targets_live_recovery_and_pending_crash_plans() {
        let (root, _configured, mut manager, mut plan) =
            updater_resume_fixture("compute-opt-out-target");
        plan.compute_mode = ManagedComputeLaunchMode::FullIntegerWorker;
        manager.active_launch_plan = Some(plan);
        manager.desired_running = true;
        assert!(manager.has_pending_or_running_compute());
        manager.clear_desired_running();
        assert!(!manager.has_pending_or_running_compute());

        let child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        manager.child = Some(child);
        assert!(manager.has_pending_or_running_compute());
        manager.active_recovery_launch = true;
        assert!(manager.running_as_observer());
        assert!(manager.has_pending_or_running_compute());
        manager.active_launch_plan.as_mut().unwrap().compute_mode =
            ManagedComputeLaunchMode::Observer;
        assert!(!manager.has_pending_or_running_compute());
        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.child = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn completed_stop_with_unproven_receipt_releases_owner_for_recovery() {
        let dir = resource_test_dir("stopped-recovery-owner");
        let shell = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let (_control, _genesis) = receipt_control_for_executable(&dir, &shell);
        let lifecycle =
            acquire_managed_lifecycle_lock_for_reconciliation(&dir.to_string_lossy()).unwrap();
        let mut manager = NodeManager::new();
        manager.lifecycle_lock = Some(lifecycle);
        manager.managed_data_dir = Some(dir.clone());
        assert!(manager.requires_completed_stop_before_start());
        assert!(probe_existing_managed_lifecycle_owner(&dir.to_string_lossy()).is_err());

        let error = manager.stop().await.unwrap_err();
        assert!(error
            .downcast_ref::<ManagedDurabilityRecoveryRequired>()
            .is_some());
        assert!(manager.lifecycle_lock.is_none());
        assert!(!manager.requires_completed_stop_before_start());
        assert!(managed_shutdown_recovery_required(&dir.to_string_lossy()).unwrap());
        let recovery_owner = acquire_managed_lifecycle_lock(&dir.to_string_lossy()).unwrap();
        drop(recovery_owner);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_recovery_stop_retains_owned_child_control_and_lifecycle_until_ack() {
        let dir = resource_test_dir("cancelled-recovery-stop");
        arc_crypto::secret_file::secure_private_directory_tree(&dir).unwrap();
        let lifecycle = acquire_managed_lifecycle_lock(&dir.to_string_lossy()).unwrap();
        let shell = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let (control, genesis) = receipt_control_for_executable(&dir, &shell);
        let request = control.request_file.clone();
        let ack_ready = dir.join("ack-ready");
        let child = Command::new(&shell)
            .args([
                "-c",
                "while [ ! -f \"$ARC_STOP_REQUEST\" ]; do sleep 0.01; done; while [ ! -f \"$ARC_ACK_READY\" ]; do sleep 0.01; done; exit 0",
            ])
            .env("ARC_STOP_REQUEST", &request)
            .env("ARC_ACK_READY", &ack_ready)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let mut manager = NodeManager::new();
        manager.child = Some(child);
        manager.shutdown_control = Some(control);
        manager.lifecycle_lock = Some(lifecycle);
        manager.managed_data_dir = Some(dir.clone());
        manager.started_at = Some(Instant::now());
        manager.desired_running = true;
        assert!(!manager.requires_completed_stop_before_start());
        manager.active_recovery_launch = true;
        assert!(manager.requires_completed_stop_before_start());
        assert!(manager.running_as_observer());

        let mut attempt = Box::pin(manager.stop());
        tokio::select! {
            result = &mut attempt => panic!("stop completed before the held ACK: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(5), async {
                while !request.is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }) => result.expect("stop request must be published before cancellation"),
        }
        drop(attempt);

        assert_eq!(manager.pid(), Some(pid));
        assert!(manager
            .child
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none());
        assert!(manager.shutdown_control.is_some());
        assert!(manager.lifecycle_lock.is_some());
        assert!(!manager.stopping.load(std::sync::atomic::Ordering::SeqCst));
        assert!(manager.requires_completed_stop_before_start());
        assert!(probe_existing_managed_lifecycle_owner(&dir.to_string_lossy()).is_err());

        let control = manager.shutdown_control.as_ref().unwrap();
        arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
            &control.data_dir,
            &control.token_bytes().unwrap(),
            &control.receipt_nonce.unwrap(),
            control.receipt_executable.as_ref().unwrap(),
            &genesis,
        )
        .unwrap();
        std::fs::write(&ack_ready, b"ready").unwrap();
        manager.stop().await.unwrap();
        assert!(!manager.is_running());
        assert!(!manager.requires_completed_stop_before_start());
        assert!(manager.shutdown_control.is_none());
        assert!(manager.lifecycle_lock.is_none());
        assert!(!manager.active_recovery_launch);
        assert!(!manager.running_as_observer());
        assert!(!managed_shutdown_recovery_required(&dir.to_string_lossy()).unwrap());
        probe_existing_managed_lifecycle_owner(&dir.to_string_lossy()).unwrap();
        drop(manager);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_requests_graceful_exit_reaps_child_and_clears_stop_state() {
        let dir = resource_test_dir("graceful-stop");
        arc_crypto::secret_file::secure_private_directory_tree(&dir).unwrap();
        let marker = dir.join("graceful");
        let ack_ready = dir.join("ack-ready");
        let shell = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let (control, genesis) = receipt_control_for_executable(&dir, &shell);
        let request = control.request_file.clone();
        let child = Command::new("sh")
            .args([
                "-c",
                "while [ ! -f \"$ARC_STOP_REQUEST\" ]; do sleep 0.01; done; printf graceful > \"$ARC_STOP_MARKER\"; while [ ! -f \"$ARC_ACK_READY\" ]; do sleep 0.01; done; exit 0",
            ])
            .env("ARC_STOP_REQUEST", &request)
            .env("ARC_STOP_MARKER", &marker)
            .env("ARC_ACK_READY", &ack_ready)
            .spawn()
            .expect("spawn disposable child");
        let pid = child.id().expect("child pid");
        let token = control.token_bytes().unwrap();
        let data = control.data_dir.clone();
        let executable = control.receipt_executable.clone().unwrap();
        let nonce = control.receipt_nonce.unwrap();
        let ack_request = request.clone();
        let ack_task = tokio::spawn(async move {
            for _ in 0..500 {
                if ack_request.is_file() {
                    arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
                        &data,
                        &token,
                        &nonce,
                        &executable,
                        &genesis,
                    )
                    .unwrap();
                    std::fs::write(ack_ready, b"ready").unwrap();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("authenticated shutdown request was never published");
        });
        let mut manager = NodeManager::new();
        manager.child = Some(child);
        manager.shutdown_control = Some(control);
        manager.started_at = Some(Instant::now());

        assert_eq!(manager.stop_owned_child().await.expect("verified stop"), 1);
        ack_task.await.unwrap();
        assert!(manager.child.is_none());
        assert!(manager.started_at.is_none());
        assert!(!manager.stopping.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "graceful",
            "authenticated request handler must run before the child is reaped"
        );

        let mut processes = sysinfo::System::new();
        processes.refresh_processes(sysinfo::ProcessesToUpdate::All, true);
        assert!(
            processes.process(sysinfo::Pid::from_u32(pid)).is_none(),
            "stop must reap the old child before an updater relaunch"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unresponsive_child_is_force_killed_only_after_grace_period() {
        let dir = resource_test_dir("unresponsive-stop");
        let shell = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let (mut control, _genesis) = receipt_control_for_executable(&dir, &shell);
        let mut child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .spawn()
            .expect("spawn TERM-resistant disposable child");
        tokio::time::sleep(Duration::from_millis(50)).await;

        let started = Instant::now();
        let error =
            terminate_owned_child(&mut child, Some(&mut control), Duration::from_millis(100))
                .await
                .expect_err("force fallback must leave the updater boundary blocked");
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(
            error.to_string().contains("required force termination"),
            "force-kill must be reported and leave the receipt armed: {error}"
        );
        assert!(child.try_wait().unwrap().is_some(), "child must be reaped");
        assert!(
            arc_crypto::secret_file::desktop_shutdown_receipt_exists(&dir).unwrap(),
            "an unproven forced stop must retain its durable fence"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn leave_undeliverable_stop_request(control: &DesktopShutdownControl) {
        write_desktop_shutdown_request(control, u32::MAX - 7).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_owned_node_that_exits_before_its_stop_request_is_gone_not_refused() {
        let dir = resource_test_dir("owned-exited-before-stop");
        let shell = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let (mut control, _genesis) = receipt_control_for_executable(&dir, &shell);
        leave_undeliverable_stop_request(&control);
        let mut child = Command::new("sh")
            .args(["-c", "sleep 1; exit 3"])
            .spawn()
            .expect("spawn disposable early-exit child");

        let error = terminate_owned_child(&mut child, Some(&mut control), Duration::from_secs(30))
            .await
            .expect_err("an exit without the WAL proof is never a clean stop");
        assert!(
            error.downcast_ref::<OwnedNodeExitedBeforeStop>().is_some(),
            "a provably gone owned child is reported as gone: {error:#}"
        );
        let message = error.to_string();
        assert!(message.contains("nothing to stop"), "{message}");
        assert!(!message.contains("refusing"), "{message}");
        let status = child.try_wait().unwrap().expect("child has exited");
        assert_eq!(status.code(), Some(3));
        assert!(
            arc_crypto::secret_file::desktop_shutdown_receipt_exists(&dir).unwrap(),
            "durability is unproven, so the receipt stays armed for recovery"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_live_owned_node_that_cannot_receive_its_stop_request_is_never_force_stopped() {
        let dir = resource_test_dir("owned-live-undelivered");
        let shell = PathBuf::from("/bin/sh").canonicalize().unwrap();
        let (mut control, _genesis) = receipt_control_for_executable(&dir, &shell);
        leave_undeliverable_stop_request(&control);
        let mut child = Command::new("sh")
            .args(["-c", "exec sleep 30"])
            .spawn()
            .expect("spawn disposable live child");

        let error = terminate_owned_child(&mut child, Some(&mut control), Duration::from_secs(30))
            .await
            .expect_err("an undelivered request must not become a stop");
        assert!(error.downcast_ref::<OwnedNodeExitedBeforeStop>().is_none());
        assert!(
            error
                .to_string()
                .contains("refusing an unauthenticated force-stop"),
            "{error:#}"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "a live node is never force-stopped without its authenticated request"
        );
        assert!(arc_crypto::secret_file::desktop_shutdown_receipt_exists(&dir).unwrap());

        child.start_kill().unwrap();
        child.wait().await.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn spawn_gone_detached_stand_in(
        dir: &Path,
    ) -> std::thread::JoinHandle<std::io::Result<std::process::ExitStatus>> {
        arc_crypto::secret_file::secure_private_directory_tree(dir).unwrap();
        let genesis = dir.join("receipt-genesis.toml");
        arc_crypto::secret_file::durably_publish_new_private(
            &genesis,
            b"[chain]\nname='desktop-stop-test'\n",
        )
        .unwrap();
        let mut control = prepare_desktop_shutdown_control(dir).unwrap();
        let mut node = std::process::Command::new("/bin/bash")
            .arg("-c")
            .arg("sleep 3; exit 1")
            .arg("arc-node")
            .arg("--data-dir")
            .arg(dir)
            .arg("--desktop-shutdown-token-file")
            .arg(&control.token_file)
            .arg("--genesis")
            .arg(&genesis)
            .spawn()
            .expect("spawn disposable detached stand-in");
        let pid = sysinfo::Pid::from_u32(node.id());
        let mut system = sysinfo::System::new();
        refresh_process_command_metadata(&mut system);
        let executable = system
            .process(pid)
            .and_then(|process| process.exe())
            .map(|exe| exe.canonicalize().unwrap_or(exe.to_path_buf()))
            .expect("stand-in executable is visible");
        control.arm_receipt(&executable, &genesis).unwrap();
        leave_undeliverable_stop_request(&control);
        std::thread::spawn(move || node.wait())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_recorded_detached_node_that_is_already_gone_is_skipped_for_recovery() {
        let dir = resource_test_dir("detached-gone");
        let reaper = spawn_gone_detached_stand_in(&dir);

        let summary = stop_detached_arc_node(None, Some(&dir))
            .await
            .expect("a gone recorded node is not a stop failure");
        assert_eq!(summary.gone_unproven, 1);
        assert_eq!(summary.stopped, 0);
        assert_eq!(summary.forced, 0);
        let status = reaper.join().unwrap().unwrap();
        assert_eq!(
            status.code(),
            Some(1),
            "it exited on its own; nothing signalled it"
        );
        assert!(
            arc_crypto::secret_file::desktop_shutdown_receipt_exists(&dir).unwrap(),
            "the receipt stays armed, so the caller reports ManagedDurabilityRecoveryRequired"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_gone_verdict_is_refused_while_a_node_still_holds_the_data_directory() {
        let dir = resource_test_dir("detached-gone-lock-held");
        let reaper = spawn_gone_detached_stand_in(&dir);
        let node_lock_path = dir.join(".arc-node.lock");
        arc_crypto::secret_file::durably_publish_new_private(
            &node_lock_path,
            b"schema=arc.node.data-lock.v1\npid=1\n",
        )
        .unwrap();
        let node_lock = arc_crypto::secret_file::open_private_read_write(&node_lock_path).unwrap();
        node_lock.try_lock_exclusive().unwrap();

        let error = stop_detached_arc_node(None, Some(&dir))
            .await
            .expect_err("a held data directory is never treated as gone");
        let message = error.to_string();
        assert!(
            message.contains("a node still holds the data directory"),
            "{message}"
        );
        assert!(!message.contains("already exited"), "{message}");
        let status = reaper.join().unwrap().unwrap();
        assert_eq!(status.code(), Some(1), "nothing signalled the stand-in");
        assert!(arc_crypto::secret_file::desktop_shutdown_receipt_exists(&dir).unwrap());

        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_data_directory_lock_probe_reports_only_a_held_lock() {
        let dir = resource_test_dir("node-lock-probe");
        arc_crypto::secret_file::secure_private_directory_tree(&dir).unwrap();
        let node_lock_path = dir.join(".arc-node.lock");
        assert!(!node_data_directory_held(&dir).unwrap());
        assert!(!node_lock_path.exists());

        arc_crypto::secret_file::durably_publish_new_private(
            &node_lock_path,
            b"schema=arc.node.data-lock.v1\npid=1\n",
        )
        .unwrap();
        assert!(!node_data_directory_held(&dir).unwrap());
        let node_lock = arc_crypto::secret_file::open_private_read_write(&node_lock_path).unwrap();
        node_lock.try_lock_exclusive().unwrap();
        assert!(node_data_directory_held(&dir).unwrap());
        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);
        assert!(!node_data_directory_held(&dir).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_data_directory_lock_probe_repairs_a_lock_created_the_way_arc_node_creates_it() {
        let dir = resource_test_dir("node-lock-probe-plain");
        arc_crypto::secret_file::secure_private_directory_tree(&dir).unwrap();
        let node_lock_path = dir.join(".arc-node.lock");
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        let node_lock = options.open(&node_lock_path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            node_lock
                .set_permissions(std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        assert!(arc_crypto::secret_file::open_private_read_write(&node_lock_path).is_err());

        node_lock.try_lock_exclusive().unwrap();
        assert!(node_data_directory_held(&dir).unwrap());
        fs2::FileExt::unlock(&node_lock).unwrap();
        drop(node_lock);
        assert!(!node_data_directory_held(&dir).unwrap());
        drop(arc_crypto::secret_file::open_private_read_write(&node_lock_path).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_recorded_windows_node_is_gone_only_when_its_retained_handle_says_so() {
        let dir = resource_test_dir("windows-handle-gone");
        std::fs::create_dir_all(&dir).unwrap();
        let control = prepare_desktop_shutdown_control(&dir).unwrap();
        let mut child = std::process::Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn disposable Windows process");
        let pid = sysinfo::Pid::from_u32(child.id());
        let result = (|| -> anyhow::Result<()> {
            let mut system = sysinfo::System::new();
            refresh_process_command_metadata(&mut system);
            let process = system
                .process(pid)
                .ok_or_else(|| anyhow::anyhow!("spawned process is not listed"))?;
            let identity = DetachedProcessIdentity {
                pid,
                start_time: process.start_time(),
                executable: process.exe().map(Path::to_path_buf).unwrap_or_default(),
            };
            let handle = WindowsProcessHandle::open(pid.as_u32(), identity.start_time)?;
            let target = ManagedDetachedProcess {
                identity,
                shutdown_control: control,
                handle,
            };
            anyhow::ensure!(
                recorded_node_state(&target) == RecordedNodeState::LiveAndOurs,
                "a live process behind its retained handle is ours"
            );

            child.kill()?;
            child.wait()?;
            anyhow::ensure!(
                recorded_node_state(&target) == RecordedNodeState::Gone,
                "an exited process behind its retained handle is gone"
            );

            let node_lock_path = target.shutdown_control.data_dir.join(".arc-node.lock");
            arc_crypto::secret_file::durably_publish_new_private(
                &node_lock_path,
                b"schema=arc.node.data-lock.v1\npid=1\n",
            )?;
            let node_lock = arc_crypto::secret_file::open_private_read_write(&node_lock_path)?;
            node_lock.try_lock_exclusive()?;
            anyhow::ensure!(
                recorded_node_state(&target) == RecordedNodeState::DataDirectoryHeld,
                "a held data directory blocks the gone verdict"
            );
            fs2::FileExt::unlock(&node_lock)?;
            drop(node_lock);
            anyhow::ensure!(recorded_node_state(&target) == RecordedNodeState::Gone);
            Ok(())
        })();
        if child.try_wait().unwrap().is_none() {
            let _ = child.kill();
        }
        let _ = child.wait();
        result.unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    async fn fixture_argv(data: &Path, start: u32) -> String {
        let path = data.join(format!("fixture-argv-{start}"));
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(argv) = std::fs::read_to_string(&path) {
                    if argv.ends_with('\n') {
                        return argv;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the fixture records each launch's argv")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_model_is_checked_again_by_every_relaunch_of_its_plan() {
        use std::os::unix::fs::PermissionsExt as _;

        let root = resource_test_dir("dropped-model-relaunch");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let binary = root.join("arc-node-fixture");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        let model = root.join("standard.gguf");
        let model_path = model.to_string_lossy().into_owned();
        std::fs::write(
            &binary,
            b"#!/bin/sh\nif [ \"${1-}\" = --help ]; then\n  printf '%s\\n' '--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery --community-rpc-url --full-integer-worker --threads --community-shard-worker --community-shard-coordinator-url --community-shard-coordinator-id --community-shard-transaction-domain --community-shard-expected-model-id --community-shard-max-working-set-bytes'\n  exit 0\nfi\nall=\"$*\"\ndata_dir=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --data-dir ]; then data_dir=\"$2\"; shift 2; else shift; fi\ndone\nstarts=0\nif [ -f \"$data_dir/fixture-starts\" ]; then starts=$(cat \"$data_dir/fixture-starts\"); fi\nstarts=$((starts + 1))\nprintf '%s' \"$starts\" > \"$data_dir/fixture-starts\"\nprintf '%s\\n' \"$all\" > \"$data_dir/fixture-argv-$starts\"\nif [ \"$starts\" -eq 2 ]; then while [ ! -f \"$data_dir/.arc-desktop-control/request\" ]; do sleep 0.01; done; sleep 0.1; exit 0; fi\nexec sleep 60\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let stored = NodeConfig {
            role: "worker".into(),
            model_path: Some(model_path.clone()),
            compute_consent: Some(true),
            data_dir: configured.clone(),
            rpc_port: 29_190,
            p2p_port: 29_191,
            worker_threads: None,
            ..NodeConfig::default()
        };
        let mut plan = ManagedLaunchPlan::capture(
            &NodeConfig {
                model_path: None,
                ..stored.clone()
            },
            &validator_key,
            &binary,
            &TestnetResources {
                seeds_file: Some(seeds),
                genesis_file: Some(genesis),
            },
        )
        .unwrap();
        plan.dropped_model = Some(model_path.clone());
        let receipt_binary = plan.binary.path.clone();
        let receipt_genesis = plan.genesis.path.clone();
        let mut manager = NodeManager::new();
        manager.test_ram_gb = Some(16);
        manager.configure_managed_data_dir(&configured).unwrap();
        manager.update_lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        manager.update_restart_plan = Some(plan);
        manager.update_restart_was_desired = true;

        manager.abort_update_relaunch().await.unwrap();
        assert_eq!(
            manager.active_model_unavailable,
            Some(ModelUnavailableReason::NotFound)
        );
        let first = fixture_argv(&data, 1).await;
        assert!(first.contains("--no-community"), "{first}");
        assert!(first.contains("--no-model-autodiscovery"), "{first}");
        assert!(!first.contains("--model "), "{first}");
        assert!(!first.contains("--community-mode"), "{first}");
        assert!(!first.contains("--community-shard-worker"), "{first}");
        assert_eq!(
            manager
                .active_launch_plan
                .as_ref()
                .unwrap()
                .dropped_model
                .as_deref(),
            Some(model_path.as_str())
        );

        std::fs::write(&model, b"GGUF").unwrap();
        let child = manager.child.as_mut().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.supervise_managed_node().await;
        assert!(manager.child.is_none());
        assert_eq!(manager.active_model_unavailable, None);
        manager.crash_restart_policy.retry_at = Some(Instant::now());
        let mut control = prepare_desktop_shutdown_control(Path::new(&configured)).unwrap();
        control
            .bind_receipt_identity(&receipt_binary, &receipt_genesis)
            .unwrap();
        let request = control.request_file.clone();
        let data_dir = control.data_dir.clone();
        let token = control.token_bytes().unwrap();
        let nonce = control.receipt_nonce.unwrap();
        let executable = control.receipt_executable.clone().unwrap();
        let receipt_genesis = control.receipt_genesis.clone().unwrap();
        let ack_task = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while !request.is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("recovery stop must publish its authenticated request");
            arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
                &data_dir,
                &token,
                &nonce,
                &executable,
                &receipt_genesis,
            )
            .unwrap();
        });
        manager.supervise_managed_node().await;
        ack_task.await.unwrap();
        assert!(
            manager.pid().is_some(),
            "the automatic retry must spawn the node"
        );
        assert_eq!(manager.active_model_unavailable, None);
        let relaunched = manager.active_launch_plan.as_ref().unwrap();
        assert_eq!(
            relaunched.config.model_path.as_deref(),
            Some(model_path.as_str())
        );
        assert_eq!(relaunched.dropped_model, None);
        let third = fixture_argv(&data, 3).await;
        let recovery = fixture_argv(&data, 2).await;
        assert!(recovery.contains("--no-community"), "{recovery}");
        assert!(recovery.contains("--no-model-autodiscovery"), "{recovery}");
        for forbidden in ["--model ", "--community-mode", "--community-shard-worker"] {
            assert!(!recovery.contains(forbidden), "{recovery}");
        }
        assert!(!third.contains("--no-community"), "{third}");
        assert!(!third.contains("--no-model-autodiscovery"), "{third}");
        assert!(third.contains(&format!("--model {model_path}")), "{third}");
        assert!(!third.contains("--community-mode"), "{third}");
        assert!(!third.contains("--full-integer-worker"), "{third}");
        assert!(third.contains("--community-shard-worker"), "{third}");
        assert!(third.contains("--threads 1"), "{third}");
        let pin = PRODUCTION_SHARD_COORDINATOR.unwrap();
        for (flag, value) in [
            ("--community-shard-coordinator-url", pin.coordinator_url),
            ("--community-shard-coordinator-id", pin.coordinator_id),
            (
                "--community-shard-transaction-domain",
                pin.transaction_domain,
            ),
            ("--community-shard-expected-model-id", pin.expected_model_id),
        ] {
            assert!(third.contains(&format!("{flag} {value}")), "{third}");
        }
        assert_eq!(
            relaunched.compute_mode,
            ManagedComputeLaunchMode::CommunityShardWorker {
                pin,
                max_working_set_bytes: 8 * crate::hardware::GIB,
            }
        );

        let mut child = manager.child.take().unwrap();
        child.start_kill().unwrap();
        child.wait().await.unwrap();
        manager.clear_desired_running();
        manager.shutdown_control = None;
        manager.lifecycle_lock = None;
        manager.active_launch_plan = None;
        drop(manager);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn captured_legacy_binary_completes_durability_recovery_and_refuses_ordinary_observer() {
        use std::os::unix::fs::PermissionsExt as _;

        let (rpc_port, p2p_port) = reserve_test_port_range();
        let root = resource_test_dir("legacy-observer-recovery");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let binary = root.join("arc-node-legacy-fixture");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        std::fs::write(
            &binary,
            b"#!/bin/sh\nif [ \"${1-}\" = --help ]; then\n  printf '%s\\n' '--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community'\n  exit 0\nfi\nall=\"$*\"\ndata_dir=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --data-dir ]; then data_dir=\"$2\"; shift 2; else shift; fi\ndone\nstarts=0\nif [ -f \"$data_dir/fixture-starts\" ]; then starts=$(cat \"$data_dir/fixture-starts\"); fi\nstarts=$((starts + 1))\nprintf '%s' \"$starts\" > \"$data_dir/fixture-starts\"\nprintf '%s\\n' \"$all\" > \"$data_dir/fixture-argv-$starts\"\nprintf 'comm=%s;model=%s\\n' \"${ARC_COMMUNITY_RPC_URLS-UNSET}\" \"${ARC_MODEL_URL-UNSET}\" > \"$data_dir/fixture-env-$starts\"\nwhile [ ! -f \"$data_dir/.arc-desktop-control/request\" ] || [ ! -f \"$data_dir/crash-retry-fixture-ack-done\" ]; do sleep 0.01; done\nrm -f \"$data_dir/.arc-desktop-control/request\" \"$data_dir/crash-retry-fixture-ack-done\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();
        let config = NodeConfig {
            role: "observer".into(),
            model_path: None,
            data_dir: configured.clone(),
            rpc_port,
            p2p_port,
            worker_threads: None,
            ..NodeConfig::default()
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };
        let plan =
            ManagedLaunchPlan::capture(&config, &validator_key, &binary, &resources).unwrap();

        let mut ordinary = NodeManager::new();
        ordinary.configure_managed_data_dir(&configured).unwrap();
        ordinary.update_lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        ordinary.update_restart_plan = Some(plan.clone());
        ordinary.update_restart_was_desired = true;
        let ordinary_err = ordinary.abort_update_relaunch().await.unwrap_err();
        let ordinary_msg = format!("{ordinary_err:#}");
        assert!(
            ordinary_msg.contains("--no-model-autodiscovery"),
            "{ordinary_msg}"
        );
        assert!(ordinary_msg.contains("update arc-node"), "{ordinary_msg}");
        assert!(!data.join("fixture-starts").exists());
        drop(ordinary);

        let mut control = prepare_desktop_shutdown_control(&data).unwrap();
        control
            .arm_receipt(&plan.binary.path, &plan.genesis.path)
            .unwrap();
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        let mut recovery = NodeManager::new();
        recovery.configure_managed_data_dir(&configured).unwrap();
        recovery.lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        recovery.active_launch_plan = Some(plan.clone());
        recovery.desired_running = true;
        recovery
            .crash_restart_policy
            .schedule_after_crash(Instant::now());
        recovery.crash_restart_policy.retry_at = Some(Instant::now());
        let ack_task = spawn_recovery_ack_task(&configured, &plan, None);
        recovery.supervise_managed_node().await;
        ack_task.await.unwrap();

        let recovery_argv = fixture_argv(&data, 1).await;
        assert!(recovery_argv.contains("--no-community"), "{recovery_argv}");
        assert!(
            !recovery_argv.contains("--no-model-autodiscovery"),
            "{recovery_argv}"
        );
        assert!(!recovery_argv.contains("--model "), "{recovery_argv}");
        assert_eq!(
            std::fs::read_to_string(data.join("fixture-env-1")).unwrap(),
            "comm=UNSET;model=UNSET\n"
        );
        assert_eq!(
            std::fs::read_to_string(data.join("fixture-starts")).unwrap(),
            "1",
            "only the durability recovery launch may execute on the legacy binary"
        );
        assert!(
            !managed_shutdown_recovery_required(&configured).unwrap(),
            "captured legacy recovery launch must clear the armed WAL receipt"
        );
        let logs = recovery.logs.lock().await;
        assert!(
            logs.iter().any(|entry| {
                entry.level == "warn"
                    && entry.message.contains("--no-model-autodiscovery")
                    && entry
                        .message
                        .contains("residual legacy default-path model auto-discovery")
            }),
            "legacy durability recovery must explicitly warn about residual unguarded model auto-discovery"
        );
        drop(logs);
        assert!(recovery.child.is_none());
        assert!(!recovery.desired_running);
        let crash = recovery.crash_info.lock().await.clone().unwrap();
        assert!(
            crash.message.contains("--no-model-autodiscovery"),
            "{}",
            crash.message
        );
        assert!(
            crash.message.contains("update arc-node"),
            "{}",
            crash.message
        );
        drop(recovery);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn configure_node_process_scrubs_polluted_env_in_spawned_child() {
        let script = "printf 'comm=%s;model=%s;keep=%s\\n' \"${ARC_COMMUNITY_RPC_URLS-UNSET}\" \"${ARC_MODEL_URL-UNSET}\" \"${ARC_TEST_KEEP_ENV-UNSET}\"";

        let mut unscrubbed = Command::new("/bin/sh");
        unscrubbed
            .arg("-c")
            .arg(script)
            .env("ARC_COMMUNITY_RPC_URLS", "https://polluted.invalid")
            .env("ARC_MODEL_URL", "https://polluted.invalid/model.gguf")
            .env("ARC_TEST_KEEP_ENV", "preserved");
        let unscrubbed_out = unscrubbed.output().await.unwrap();
        assert!(unscrubbed_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&unscrubbed_out.stdout),
            "comm=https://polluted.invalid;model=https://polluted.invalid/model.gguf;keep=preserved\n"
        );

        let mut scrubbed = Command::new("/bin/sh");
        scrubbed
            .arg("-c")
            .arg(script)
            .env("ARC_COMMUNITY_RPC_URLS", "https://polluted.invalid")
            .env("ARC_MODEL_URL", "https://polluted.invalid/model.gguf")
            .env("ARC_TEST_KEEP_ENV", "preserved");
        configure_node_process(&mut scrubbed);
        let scrubbed_out = scrubbed.output().await.unwrap();
        assert!(scrubbed_out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&scrubbed_out.stdout),
            "comm=UNSET;model=UNSET;keep=preserved\n"
        );
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn managed_environment_fixture_child() {
        for (label, variable) in [
            ("comm", "ARC_COMMUNITY_RPC_URLS"),
            ("model", "ARC_MODEL_URL"),
            ("keep", "ARC_TEST_KEEP_ENV"),
        ] {
            println!(
                "{label}={}",
                std::env::var(variable).unwrap_or_else(|_| "UNSET".into())
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn configure_node_process_scrubs_polluted_env_in_spawned_child() {
        let executable = std::env::current_exe().unwrap();
        let arguments = [
            "--ignored",
            "--exact",
            "node_manager::tests::managed_environment_fixture_child",
            "--nocapture",
        ];

        let mut unscrubbed = Command::new(&executable);
        unscrubbed
            .args(arguments)
            .env("ARC_COMMUNITY_RPC_URLS", "https://polluted.invalid")
            .env("ARC_MODEL_URL", "https://polluted.invalid/model.gguf")
            .env("ARC_TEST_KEEP_ENV", "preserved");
        let unscrubbed_out = unscrubbed.output().await.unwrap();
        assert!(unscrubbed_out.status.success());
        let unscrubbed_text = String::from_utf8_lossy(&unscrubbed_out.stdout);
        assert!(
            unscrubbed_text.contains("comm=https://polluted.invalid"),
            "{unscrubbed_text}"
        );
        assert!(
            unscrubbed_text.contains("model=https://polluted.invalid/model.gguf"),
            "{unscrubbed_text}"
        );
        assert!(
            unscrubbed_text.contains("keep=preserved"),
            "{unscrubbed_text}"
        );

        let mut scrubbed = Command::new(&executable);
        scrubbed
            .args(arguments)
            .env("ARC_COMMUNITY_RPC_URLS", "https://polluted.invalid")
            .env("ARC_MODEL_URL", "https://polluted.invalid/model.gguf")
            .env("ARC_TEST_KEEP_ENV", "preserved");
        configure_node_process(&mut scrubbed);
        let scrubbed_out = scrubbed.output().await.unwrap();
        assert!(scrubbed_out.status.success());
        let scrubbed_text = String::from_utf8_lossy(&scrubbed_out.stdout);
        assert!(scrubbed_text.contains("comm=UNSET"), "{scrubbed_text}");
        assert!(scrubbed_text.contains("model=UNSET"), "{scrubbed_text}");
        assert!(scrubbed_text.contains("keep=preserved"), "{scrubbed_text}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cold_start_recovers_captured_legacy_binary_then_refuses_ordinary_observer() {
        use std::os::unix::fs::PermissionsExt as _;

        let (rpc_port, p2p_port) = reserve_test_port_range();
        let root = resource_test_dir("cold-start-legacy-observer");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let legacy_binary = root.join("arc-node-cold-legacy-fixture");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        std::fs::write(
            &legacy_binary,
            b"#!/bin/sh\nif [ \"${1-}\" = --help ]; then\n  printf '%s\\n' '--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community'\n  exit 0\nfi\nall=\"$*\"\ndata_dir=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --data-dir ]; then data_dir=\"$2\"; shift 2; else shift; fi\ndone\nstarts=0\nif [ -f \"$data_dir/fixture-starts\" ]; then starts=$(cat \"$data_dir/fixture-starts\"); fi\nstarts=$((starts + 1))\nprintf '%s' \"$starts\" > \"$data_dir/fixture-starts\"\nprintf '%s\\n' \"$all\" > \"$data_dir/fixture-argv-$starts\"\nwhile [ ! -f \"$data_dir/.arc-desktop-control/request\" ] || [ ! -f \"$data_dir/crash-retry-fixture-ack-done\" ]; do sleep 0.01; done\nrm -f \"$data_dir/.arc-desktop-control/request\" \"$data_dir/crash-retry-fixture-ack-done\"\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&legacy_binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();

        let config = NodeConfig {
            role: "observer".into(),
            model_path: None,
            data_dir: configured.clone(),
            rpc_port,
            p2p_port,
            worker_threads: None,
            ..NodeConfig::default()
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };

        let prep_lock = acquire_managed_lifecycle_lock(&configured).unwrap();
        let stable_resources =
            materialize_stable_testnet_resources(&data, &resources, &prep_lock).unwrap();
        let mut control = prepare_desktop_shutdown_control(&data).unwrap();
        let persisted_binary = persist_managed_executable_identity(&data, &legacy_binary).unwrap();
        drop(prep_lock);

        let stable_genesis = stable_resources.genesis_file.as_ref().unwrap();
        control
            .arm_receipt(&persisted_binary, stable_genesis)
            .unwrap();
        assert!(managed_shutdown_recovery_required(&configured).unwrap());

        let mut recovery = NodeManager::new();
        recovery.configure_managed_data_dir(&configured).unwrap();
        recovery.test_binary_override = Some(root.join("unused-during-cold-recovery"));
        let recovery_lock = acquire_managed_lifecycle_lock(&configured).unwrap();
        recovery
            .start(&config, &validator_key, &resources, recovery_lock)
            .await
            .unwrap();
        assert!(recovery.active_recovery_launch);

        let recovery_argv = fixture_argv(&data, 1).await;
        assert!(recovery_argv.contains("--no-community"), "{recovery_argv}");
        assert!(
            !recovery_argv.contains("--no-model-autodiscovery"),
            "{recovery_argv}"
        );
        assert!(!recovery_argv.contains("--model "), "{recovery_argv}");
        {
            let logs = recovery.logs.lock().await;
            assert!(
                logs.iter().any(|entry| {
                    entry.level == "warn"
                        && entry.message.contains("--no-model-autodiscovery")
                        && entry
                            .message
                            .contains("residual legacy default-path model auto-discovery")
                }),
                "cold durability recovery must warn about residual legacy model auto-discovery"
            );
        }

        let recovery_plan = ManagedLaunchPlan::capture(
            &config,
            &validator_key,
            &persisted_binary,
            &stable_resources,
        )
        .unwrap();
        let ack_task = spawn_recovery_ack_task(&configured, &recovery_plan, None);
        recovery.stop().await.unwrap();
        ack_task.await.unwrap();
        assert!(!managed_shutdown_recovery_required(&configured).unwrap());
        drop(recovery);

        let mut ordinary = NodeManager::new();
        ordinary.configure_managed_data_dir(&configured).unwrap();
        ordinary.test_binary_override = Some(legacy_binary.clone());
        let ordinary_lock = acquire_managed_lifecycle_lock(&configured).unwrap();
        let ordinary_err = ordinary
            .start(&config, &validator_key, &resources, ordinary_lock)
            .await
            .expect_err("cold ordinary observer start must fail closed on legacy binary");
        let ordinary_msg = format!("{ordinary_err:#}");
        assert!(
            ordinary_msg.contains("--no-model-autodiscovery"),
            "{ordinary_msg}"
        );
        assert!(ordinary_msg.contains("update arc-node"), "{ordinary_msg}");
        assert_eq!(
            std::fs::read_to_string(data.join("fixture-starts")).unwrap(),
            "1",
            "ordinary cold start must fail before spawning the legacy binary"
        );
        drop(ordinary);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn binary_help_probe_enforces_stdout_only_status_bounds_and_non_poisoning_cache() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let write_script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };

        let probe_count = dir.path().join("probe-count");
        let single = write_script(
            "single-probe",
            &format!(
                "#!/bin/sh\nprintf '1\\n' >> \"{}\"\nprintf '%s\\n' '--no-community --no-model-autodiscovery'\nexit 0\n",
                probe_count.display()
            ),
        );
        assert!(binary_supports_flag(&single, "--no-community"));
        assert!(binary_supports_flag(&single, "--no-model-autodiscovery"));
        assert!(!binary_supports_flag(&single, "--missing-flag"));
        assert_eq!(
            std::fs::read_to_string(&probe_count).unwrap(),
            "1\n",
            "identical binary identity must probe --help once and reuse cached whole tokens"
        );

        let replacement = write_script(
            "single-probe.next",
            "#!/bin/sh\nprintf '%s\\n' '--no-community'\nexit 0\n",
        );
        std::fs::rename(&replacement, &single).unwrap();
        assert!(binary_supports_flag(&single, "--no-community"));
        assert!(!binary_supports_flag(&single, "--no-model-autodiscovery"));

        for (name, exit_code) in [("nonzero-1", 1), ("nonzero-2", 2)] {
            let nonzero = write_script(
                name,
                &format!(
                    "#!/bin/sh\nprintf '%s\\n' '--no-model-autodiscovery'\nprintf '%s\\n' '--no-model-autodiscovery' >&2\nexit {exit_code}\n"
                ),
            );
            assert!(matches!(
                probe_binary_help_tokens(&nonzero),
                Err(BinaryHelpProbeError::NonZeroExit { .. })
            ));
            assert!(!binary_supports_flag(&nonzero, "--no-model-autodiscovery"));
        }

        let stderr_only = write_script(
            "stderr-only",
            "#!/bin/sh\nprintf '%s\\n' '--no-community --no-model-autodiscovery' >&2\nexit 0\n",
        );
        assert!(!binary_supports_flag(
            &stderr_only,
            "--no-model-autodiscovery"
        ));
        assert!(!binary_supports_flag(&stderr_only, "--no-community"));

        let substring_only = write_script(
            "substring-only",
            "#!/bin/sh\nprintf '%s\\n' '--no-model-autodiscovery-v2 foo--no-model-autodiscovery no-model-autodiscovery'\nexit 0\n",
        );
        assert!(!binary_supports_flag(
            &substring_only,
            "--no-model-autodiscovery"
        ));

        let hang_pid_file = dir.path().join("hang-descendant.pid");
        let hanging = write_script(
            "hanging-descendant",
            &format!(
                "#!/bin/sh\nsleep 60 &\nprintf '%s\\n' \"$!\" > \"{}\"\nexit 0\n",
                hang_pid_file.display()
            ),
        );
        let hang_started = Instant::now();
        let hang_error = probe_binary_help_tokens_with_limits(
            &hanging,
            Duration::from_millis(250),
            crate::bounded_probe::DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .expect_err("hanging --help with descendant holding stdout open must fail closed");
        assert!(
            matches!(
                hang_error,
                BinaryHelpProbeError::Bounded {
                    error: crate::bounded_probe::BoundedProbeError::Timeout(_),
                    ..
                }
            ),
            "expected bounded timeout for hanging descendant probe, got: {hang_error:?} ({hang_error})"
        );
        assert!(hang_started.elapsed() < Duration::from_secs(4));
        let pid_deadline = Instant::now() + Duration::from_secs(2);
        let descendant_pid: libc::pid_t = loop {
            if let Ok(text) = std::fs::read_to_string(&hang_pid_file) {
                if let Ok(pid) = text.trim().parse::<libc::pid_t>() {
                    break pid;
                }
            }
            assert!(Instant::now() < pid_deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        let exit_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let live = unsafe { libc::kill(descendant_pid, 0) };
            if live != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                break;
            }
            assert!(
                Instant::now() < exit_deadline,
                "descendant PID {descendant_pid} survived probe timeout"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        let oversized = write_script(
            "oversized-help",
            "#!/bin/sh\nline='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'\ni=0\nwhile [ \"$i\" -lt 1100 ]; do\n  printf '%s\\n' \"$line\"\n  i=$((i + 1))\ndone\nprintf '%s\\n' '--no-model-autodiscovery'\nexit 0\n",
        );
        let oversized_err = probe_binary_help_tokens(&oversized)
            .expect_err("oversized --help stdout must fail closed");
        assert!(
            matches!(
                oversized_err,
                BinaryHelpProbeError::Bounded {
                    error: crate::bounded_probe::BoundedProbeError::OutputLimitExceeded {
                        stream: "stdout",
                        limit: crate::bounded_probe::DEFAULT_PROBE_MAX_STDOUT_BYTES,
                    },
                    ..
                }
            ),
            "expected output limit error for oversized help probe, got: {oversized_err:?} ({oversized_err})"
        );
        assert!(!binary_supports_flag(
            &oversized,
            "--no-model-autodiscovery"
        ));

        let fail_once_marker = dir.path().join("fail-once");
        std::fs::write(&fail_once_marker, b"fail").unwrap();
        let transient = write_script(
            "transient-nonzero",
            &format!(
                "#!/bin/sh\nif [ -f \"{}\" ]; then\n  exit 1\nfi\nprintf '%s\\n' '--no-community --no-model-autodiscovery'\nexit 0\n",
                fail_once_marker.display()
            ),
        );
        assert!(matches!(
            probe_binary_help_tokens(&transient),
            Err(BinaryHelpProbeError::NonZeroExit { .. })
        ));
        assert!(!binary_supports_flag(
            &transient,
            "--no-model-autodiscovery"
        ));
        std::fs::remove_file(&fail_once_marker).unwrap();
        assert!(
            binary_supports_flag(&transient, "--no-model-autodiscovery"),
            "transient non-zero exit must not poison cache for unchanged binary identity"
        );
        assert!(binary_supports_flag(&transient, "--no-community"));

        let hang_once_marker = dir.path().join("hang-once");
        std::fs::write(&hang_once_marker, b"hang").unwrap();
        let transient_hang = write_script(
            "transient-hang",
            &format!(
                "#!/bin/sh\nif [ -f \"{}\" ]; then\n  sleep 60\nfi\nprintf '%s\\n' '--no-model-autodiscovery'\nexit 0\n",
                hang_once_marker.display()
            ),
        );
        let transient_hang_err = probe_binary_help_tokens_with_limits(
            &transient_hang,
            Duration::from_millis(200),
            crate::bounded_probe::DEFAULT_PROBE_MAX_STDOUT_BYTES,
        )
        .expect_err("transient hanging --help must time out cleanly");
        assert!(
            matches!(
                transient_hang_err,
                BinaryHelpProbeError::Bounded {
                    error: crate::bounded_probe::BoundedProbeError::Timeout(_),
                    ..
                }
            ),
            "expected bounded timeout for transient hang probe, got: {transient_hang_err:?} ({transient_hang_err})"
        );
        std::fs::remove_file(&hang_once_marker).unwrap();
        assert!(
            binary_supports_flag(&transient_hang, "--no-model-autodiscovery"),
            "transient timeout must not poison cache for unchanged binary identity"
        );

        let closed_bg_pid_file = dir.path().join("closed-bg-descendant.pid");
        let closed_bg = write_script(
            "closed-stdout-bg",
            &format!(
                "#!/bin/sh\nsleep 60 >/dev/null 2>&1 &\nprintf '%s\\n' \"$!\" > \"{}\"\nprintf '%s\\n' '--no-community --no-model-autodiscovery'\nexit 0\n",
                closed_bg_pid_file.display()
            ),
        );
        assert!(binary_supports_flag(&closed_bg, "--no-model-autodiscovery"));
        let bg_pid_deadline = Instant::now() + Duration::from_secs(2);
        let closed_bg_pid: libc::pid_t = loop {
            if let Some(pid) = std::fs::read_to_string(&closed_bg_pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<libc::pid_t>().ok())
            {
                break pid;
            }
            assert!(Instant::now() < bg_pid_deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        let bg_exit_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let bg_live = unsafe { libc::kill(closed_bg_pid, 0) };
            if bg_live != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                break;
            }
            assert!(
                Instant::now() < bg_exit_deadline,
                "closed-stdout background descendant PID {closed_bg_pid} survived successful help probe"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unresolved_probe_ownership_blocks_launch_and_retry_without_caching() {
        use std::os::unix::fs::PermissionsExt as _;

        struct KillPidOnDrop(Option<libc::pid_t>);
        impl Drop for KillPidOnDrop {
            fn drop(&mut self) {
                if let Some(pid) = self.0.take().filter(|pid| *pid > 0) {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }

        let (rpc_port, p2p_port) = reserve_test_port_range();
        let root = resource_test_dir("unresolved-probe-ownership");
        let data = root.join("data-v3");
        arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
        let configured = data.to_string_lossy().into_owned();
        let binary = root.join("arc-node-escaped-probe-fixture");
        let escaped_pid_file = root.join("escaped-probe.pid");
        let launch_marker = root.join("launched-after-unresolved-probe");
        let validator_key = root.join("validator.json");
        let seeds = root.join("testnet-seeds.txt");
        let genesis = root.join("genesis.toml");
        std::fs::write(
            &binary,
            format!(
                "#!/usr/bin/env python3\nimport os, sys, time\nif len(sys.argv) > 1 and sys.argv[1] == '--help':\n    r, w = os.pipe()\n    pid = os.fork()\n    if pid == 0:\n        os.close(r)\n        os.setsid()\n        os.close(1)\n        with open({:?}, 'w') as f:\n            f.write(f'{{os.getpid()}}\\n')\n        os.write(w, b'1')\n        os.close(w)\n        time.sleep(10)\n        os._exit(0)\n    os.close(w)\n    os.read(r, 1)\n    os.close(r)\n    os.write(1, b'--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery\\n')\n    os._exit(0)\nwith open({:?}, 'w') as f:\n    f.write('launched\\n')\nos._exit(0)\n",
                escaped_pid_file.to_string_lossy(),
                launch_marker.to_string_lossy(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(&validator_key, b"exact validator identity").unwrap();
        std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
        std::fs::write(&genesis, b"[chain]\nname='arc-testnet'\n").unwrap();

        let config = NodeConfig {
            role: "observer".into(),
            model_path: None,
            data_dir: configured.clone(),
            rpc_port,
            p2p_port,
            worker_threads: None,
            ..NodeConfig::default()
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };
        let plan =
            ManagedLaunchPlan::capture(&config, &validator_key, &binary, &resources).unwrap();

        let mut supervised = NodeManager::new();
        supervised.configure_managed_data_dir(&configured).unwrap();
        supervised.lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
        supervised.active_launch_plan = Some(plan);
        supervised.desired_running = true;
        supervised
            .crash_restart_policy
            .schedule_after_crash(Instant::now());
        supervised.crash_restart_policy.retry_at = Some(Instant::now());
        supervised.supervise_managed_node().await;

        let first_pid = std::fs::read_to_string(&escaped_pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<libc::pid_t>().ok());
        let first_cleanup = KillPidOnDrop(first_pid);
        assert!(
            first_pid.is_some(),
            "escaped probe fixture should record its descendant PID"
        );
        assert!(supervised.child.is_none());
        assert!(
            !supervised.desired_running,
            "unresolved probe ownership must stop automatic retries"
        );
        assert!(supervised.crash_restart_policy.retry_at.is_none());
        let crash = supervised.crash_info.lock().await.clone().unwrap();
        assert!(
            crash.message.contains("probe teardown failed"),
            "{}",
            crash.message
        );
        assert!(
            !launch_marker.exists(),
            "unresolved probe ownership must refuse launching arc-node"
        );
        drop(first_cleanup);
        drop(supervised);

        let _ = std::fs::remove_file(&escaped_pid_file);
        let mut cold = NodeManager::new();
        cold.configure_managed_data_dir(&configured).unwrap();
        cold.test_binary_override = Some(binary.clone());
        let cold_lock = acquire_managed_lifecycle_lock(&configured).unwrap();
        let cold_result = cold
            .start(&config, &validator_key, &resources, cold_lock)
            .await;
        let second_pid = std::fs::read_to_string(&escaped_pid_file)
            .ok()
            .and_then(|text| text.trim().parse::<libc::pid_t>().ok());
        let second_cleanup = KillPidOnDrop(second_pid);
        assert!(
            second_pid.is_some(),
            "cold launch must re-run probe instead of hitting a stale cache"
        );
        let cold_err = cold_result.expect_err("unresolved probe ownership must fail closed");
        let cold_msg = format!("{cold_err:#}");
        assert!(cold_msg.contains("probe teardown failed"), "{cold_msg}");
        assert!(!launch_marker.exists());
        let cache_key = binary_help_cache_key(&binary).unwrap();
        assert!(
            !binary_help_cache().lock().unwrap().contains_key(&cache_key),
            "unresolved probe teardown must never populate the help cache"
        );
        drop(second_cleanup);
        drop(cold);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recorded_node_is_gone_only_when_its_launch_identity_no_longer_answers() {
        let identity = DetachedProcessIdentity {
            pid: sysinfo::Pid::from_u32(4_242),
            start_time: 1_000,
            executable: PathBuf::from("/opt/arc/bin/arc-node"),
        };
        let observed = |start_time: u64, executable: Option<&str>| ObservedProcess {
            start_time,
            executable: executable.map(PathBuf::from),
        };

        assert_eq!(
            classify_recorded_node(&identity, None),
            RecordedNodeState::Gone
        );
        assert_eq!(
            classify_recorded_node(
                &identity,
                Some(&observed(1_001, Some("/opt/arc/bin/arc-node")))
            ),
            RecordedNodeState::Gone
        );
        assert_eq!(
            classify_recorded_node(&identity, Some(&observed(1_000, Some("/usr/bin/other")))),
            RecordedNodeState::Gone
        );
        assert_eq!(
            classify_recorded_node(
                &identity,
                Some(&observed(1_000, Some("/opt/arc/bin/arc-node")))
            ),
            RecordedNodeState::LiveAndOurs
        );
        assert_eq!(
            classify_recorded_node(&identity, Some(&observed(1_000, None))),
            RecordedNodeState::Unproven
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_recorded_node_stays_ours_until_its_process_is_gone() {
        let sleeper = PathBuf::from("/bin/sleep").canonicalize().unwrap();
        let mut target = std::process::Command::new(&sleeper)
            .arg("30")
            .spawn()
            .unwrap();
        let pid = sysinfo::Pid::from_u32(target.id());
        let result = (|| -> anyhow::Result<()> {
            let mut system = sysinfo::System::new();
            refresh_process_command_metadata(&mut system);
            let process = system
                .process(pid)
                .ok_or_else(|| anyhow::anyhow!("spawned process is not listed"))?;
            let exe = process
                .exe()
                .ok_or_else(|| anyhow::anyhow!("spawned process has no executable path"))?;
            let identity = DetachedProcessIdentity {
                pid,
                start_time: process.start_time(),
                executable: exe.canonicalize().unwrap_or(exe.to_path_buf()),
            };
            anyhow::ensure!(
                observe_recorded_node(&identity) == RecordedNodeState::LiveAndOurs,
                "a live recorded process with its exact identity is ours"
            );
            let later = DetachedProcessIdentity {
                start_time: identity.start_time + 1,
                ..identity.clone()
            };
            anyhow::ensure!(observe_recorded_node(&later) == RecordedNodeState::Gone);
            let other = DetachedProcessIdentity {
                executable: PathBuf::from("/nonexistent/arc-node"),
                ..identity.clone()
            };
            anyhow::ensure!(observe_recorded_node(&other) == RecordedNodeState::Gone);

            target.kill()?;
            target.wait()?;
            anyhow::ensure!(
                observe_recorded_node(&identity) == RecordedNodeState::Gone,
                "a reaped process is gone"
            );
            Ok(())
        })();
        if target.try_wait().unwrap().is_none() {
            let _ = target.kill();
        }
        let _ = target.wait();
        result.unwrap();
    }

    #[test]
    fn durability_recovery_error_remains_typed_through_context() {
        let error = anyhow::Error::new(ManagedDurabilityRecoveryRequired {
            reason: "test fence".into(),
        })
        .context("startup reconciliation");
        assert!(is_managed_durability_recovery_required(&error));
        assert!(!is_managed_durability_recovery_required(&anyhow::anyhow!(
            "detached process is still live"
        )));
    }

    #[cfg(unix)]
    #[test]
    fn legacy_health_requires_exact_ready_public_release_version() {
        let versions = ["0.7.7", "0.7.10", "0.7.11"];
        assert!(legacy_v07_health_ready(
            &serde_json::json!({"status": "ok", "version": "0.7.11"}),
            &versions,
        )
        .unwrap());
        assert!(
            !legacy_v07_health_ready(&serde_json::json!({"status": "starting"}), &versions)
                .unwrap()
        );
        assert!(legacy_v07_health_ready(
            &serde_json::json!({"status": "ok", "version": "0.8.0"}),
            &versions,
        )
        .is_err());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn unix_legacy_handle_signals_only_the_retained_process_identity() {
        let executable = PathBuf::from("/bin/sleep").canonicalize().unwrap();
        let mut target = std::process::Command::new(&executable)
            .arg("30")
            .spawn()
            .unwrap();
        let mut unrelated = std::process::Command::new(&executable)
            .arg("30")
            .spawn()
            .unwrap();
        let result = (|| -> anyhow::Result<()> {
            let handle = UnixLegacyProcessHandle::open(target.id(), &executable)?;
            anyhow::ensure!(handle.is_live()?, "retained target must start live");
            handle.signal_term()?;
            let deadline = Instant::now() + Duration::from_secs(5);
            while handle.is_live()? {
                anyhow::ensure!(Instant::now() < deadline, "target did not exit");
                std::thread::sleep(Duration::from_millis(10));
            }
            anyhow::ensure!(
                unrelated.try_wait()?.is_none(),
                "kernel-bound signal affected an unrelated process"
            );
            Ok(())
        })();
        if target.try_wait().unwrap().is_none() {
            let _ = target.kill();
        }
        let _ = target.wait();
        if unrelated.try_wait().unwrap().is_none() {
            let _ = unrelated.kill();
        }
        let _ = unrelated.wait();
        result.unwrap();
    }

    include!("quiescence_response_regressions.rs");
}

#[cfg(test)]
mod effective_launch_config_tests {
    use super::*;

    #[test]
    fn legacy_tilde_model_path_survives_preflight_without_rewriting_saved_settings() {
        let home = tempfile::tempdir().unwrap();
        let model = home.path().join(".arc/models/llama-2-7b-chat.Q4_K_M.gguf");
        std::fs::create_dir_all(model.parent().unwrap()).unwrap();
        std::fs::write(&model, b"model preflight fixture").unwrap();
        let stored = NodeConfig {
            role: "worker".into(),
            model_path: Some("~/.arc/models/llama-2-7b-chat.Q4_K_M.gguf".into()),
            compute_consent: Some(true),
            ..NodeConfig::default()
        };
        let mut launched = effective_launch_config_for_ram(&stored, 16);
        expand_launch_model_path(&mut launched, home.path());
        assert_eq!(launched.model_path.as_deref(), model.to_str());
        assert!(drop_unavailable_model(&mut launched).is_none());
        assert!(configured_model_unavailable(&launched).is_none());
        let mut command = Command::new("arc-node");
        append_compute_launch_args(&mut command, &launched);
        let args: Vec<_> = command.as_std().get_args().collect();
        assert!(args
            .windows(2)
            .any(|pair| pair[0] == "--model" && pair[1] == model.as_os_str()));
        assert_eq!(
            stored.model_path.as_deref(),
            Some("~/.arc/models/llama-2-7b-chat.Q4_K_M.gguf")
        );
        for consent in [Some(true), Some(false)] {
            let restricted = NodeConfig {
                compute_consent: consent,
                ..stored.clone()
            };
            let mut launched = effective_launch_config_for_ram(&restricted, 8);
            expand_launch_model_path(&mut launched, home.path());
            assert_eq!(launched.model_path, None);
            assert_eq!(launched.role, "observer");
        }
        let opted_out = NodeConfig {
            compute_consent: Some(false),
            ..stored
        };
        let mut launched = effective_launch_config_for_ram(&opted_out, 16);
        expand_launch_model_path(&mut launched, home.path());
        assert_eq!(launched.model_path, None);
    }

    fn worker_with_model(consent: Option<bool>) -> NodeConfig {
        NodeConfig {
            role: "worker".into(),
            model_path: Some("/models/standard.gguf".into()),
            compute_consent: consent,
            prevent_sleep_during_jobs: Some(true),
            ..NodeConfig::default()
        }
    }

    #[test]
    fn a_withdrawn_consent_launches_an_observer_without_the_model() {
        let stored = worker_with_model(Some(false));
        let launched = effective_launch_config_for_ram(&stored, 16);
        assert!(matches!(launched, std::borrow::Cow::Owned(_)));
        assert_eq!(launched.role, "observer");
        assert_eq!(launched.model_path, None);
        assert!(!keep_awake_during_jobs_requested(&launched));
        assert!(!(launched.role == "worker" && launched.model_path.is_some()));
        assert_eq!(launched.rpc_port, stored.rpc_port);
        assert_eq!(launched.p2p_port, stored.p2p_port);
        assert_eq!(launched.data_dir, stored.data_dir);
        assert_eq!(launched.compute_consent, Some(false));
    }

    #[test]
    fn consent_given_or_never_asked_launches_the_stored_config_unchanged() {
        for consent in [Some(true), None] {
            let stored = worker_with_model(consent);
            let launched = effective_launch_config_for_ram(&stored, 16);
            assert!(
                matches!(launched, std::borrow::Cow::Borrowed(_)),
                "{consent:?}"
            );
            assert_eq!(launched.role, "worker");
            assert_eq!(launched.model_path, stored.model_path);
            assert!(keep_awake_during_jobs_requested(&launched));
        }
    }

    fn compute_args(config: &NodeConfig) -> Vec<String> {
        let mut command = Command::new("arc-node-not-executed");
        append_compute_launch_args(&mut command, config);
        command
            .as_std()
            .get_args()
            .map(|arg| arg.to_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn below_floor_launch_omits_saved_model_and_worker_flags_after_disk_reload() {
        use crate::store::Store;
        for role in ["observer", "worker"] {
            for consent in [None, Some(false), Some(true)] {
                let dir = tempfile::tempdir().unwrap();
                let model = dir.path().join("standard.gguf");
                std::fs::write(&model, b"GGUF").unwrap();
                let stored = NodeConfig {
                    role: role.into(),
                    model_path: Some(model.to_str().unwrap().into()),
                    worker_threads: Some(3),
                    ..worker_with_model(consent)
                };
                Store {
                    config: Some(stored.clone()),
                    ..Store::default()
                }
                .save_to(dir.path())
                .unwrap();
                let before = std::fs::read(dir.path().join("store.json")).unwrap();
                let reopened = Store::load_from(dir.path()).config.unwrap();
                for ram_gb in [0, 8, 12, 15] {
                    let mut launched = effective_launch_config_for_ram(&reopened, ram_gb);
                    assert_eq!(launched.role, "observer");
                    assert_eq!(launched.model_path, None);
                    assert!(compute_args(&launched).is_empty());
                    assert!(!keep_awake_during_jobs_requested(&launched));
                    assert!(drop_unavailable_model(&mut launched).is_none());
                    let mut expected = stored.clone();
                    expected.role = "observer".into();
                    expected.model_path = None;
                    assert_eq!(
                        serde_json::to_value(&*launched).unwrap(),
                        serde_json::to_value(expected).unwrap()
                    );
                }
                assert_eq!(
                    std::fs::read(dir.path().join("store.json")).unwrap(),
                    before
                );
                assert_eq!(
                    serde_json::to_value(Store::load_from(dir.path()).config.unwrap()).unwrap(),
                    serde_json::to_value(stored).unwrap()
                );
            }
        }
    }

    #[test]
    fn eligible_worker_keeps_model_and_worker_arguments() {
        for consent in [None, Some(true)] {
            for ram_gb in [16, 32, 64] {
                let stored = worker_with_model(consent);
                let launched = effective_launch_config_for_ram(&stored, ram_gb);
                assert!(matches!(launched, std::borrow::Cow::Borrowed(_)));
                let args = compute_args(&launched);
                assert!(args.iter().any(|arg| arg == "--community-mode"));
                assert!(args.iter().any(|arg| arg == "--full-integer-worker"));
                assert!(args.iter().any(|arg| arg == "--community-rpc-url"));
                let model_index = args.iter().position(|arg| arg == "--model").unwrap();
                assert_eq!(args[model_index + 1], stored.model_path.as_deref().unwrap());
                assert!(keep_awake_during_jobs_requested(&launched));
            }
        }
    }

    #[test]
    fn an_observer_is_never_rewritten() {
        for consent in [Some(false), Some(true), None] {
            let observer = NodeConfig {
                role: "observer".into(),
                model_path: None,
                compute_consent: consent,
                ..NodeConfig::default()
            };
            assert!(matches!(
                effective_launch_config_for_ram(&observer, 16),
                std::borrow::Cow::Borrowed(_)
            ));
        }
    }
}

#[cfg(test)]
mod model_preflight_tests {
    use super::*;

    fn test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "arc-model-preflight-{label}-{}-{}",
            std::process::id(),
            uuid_like()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn consenting_worker(model: &Path) -> NodeConfig {
        NodeConfig {
            role: "worker".into(),
            model_path: Some(model.to_string_lossy().into_owned()),
            compute_consent: Some(true),
            prevent_sleep_during_jobs: Some(true),
            ..NodeConfig::default()
        }
    }

    #[test]
    fn a_missing_model_launches_an_observer_without_worker_flags_or_model() {
        let dir = test_dir("missing");
        let missing = dir.join("standard.gguf");
        let stored = consenting_worker(&missing);

        let mut launched = effective_launch_config_for_ram(&stored, 16);
        let preflight = drop_unavailable_model(&mut launched).expect("missing model is reported");
        assert_eq!(preflight.reason, ModelUnavailableReason::NotFound);
        assert_eq!(launched.model_path, None);
        assert!(!(launched.role == "worker" && launched.model_path.is_some()));
        assert!(!keep_awake_during_jobs_requested(&launched));
        assert_eq!(
            stored.model_path.as_deref(),
            Some(missing.to_string_lossy().as_ref())
        );
        assert_eq!(launched.rpc_port, stored.rpc_port);
        assert_eq!(launched.data_dir, stored.data_dir);
        assert_eq!(launched.compute_consent, Some(true));

        let message = preflight.log_message();
        assert!(message.contains("model file not found"), "{message}");
        assert!(message.contains("observer"), "{message}");
        assert!(!message.contains("cannot be read"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_model_path_that_is_not_a_readable_file_is_unreadable_not_missing() {
        let dir = test_dir("not-a-file");
        let not_a_file = dir.join("standard.gguf");
        std::fs::create_dir(&not_a_file).unwrap();
        let stored = consenting_worker(&not_a_file);

        let mut launched = effective_launch_config_for_ram(&stored, 16);
        let preflight = drop_unavailable_model(&mut launched).expect("unusable model is reported");
        assert_eq!(preflight.reason, ModelUnavailableReason::Unreadable);
        assert_eq!(launched.model_path, None);
        assert!(!(launched.role == "worker" && launched.model_path.is_some()));
        let message = preflight.log_message();
        assert!(message.contains("cannot be read"), "{message}");
        assert!(!message.contains("not found"), "{message}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_permission_error_is_unreadable_where_exists_would_say_missing() {
        use std::os::unix::fs::PermissionsExt as _;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = test_dir("permission");
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        let model = locked.join("standard.gguf");
        std::fs::write(&model, b"GGUF").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let exists = model.exists();
        let preflight = ModelPreflight::check(&model);

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!exists, "the case Path::exists gets wrong");
        let preflight = preflight.expect("an unreachable model is reported");
        assert_eq!(preflight.reason, ModelUnavailableReason::Unreadable);
        assert!(preflight.detail.is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_readable_model_launches_the_stored_config_unchanged() {
        let dir = test_dir("present");
        let model = dir.join("standard.gguf");
        std::fs::write(&model, b"GGUF").unwrap();
        let stored = consenting_worker(&model);

        let mut launched = effective_launch_config_for_ram(&stored, 16);
        assert!(drop_unavailable_model(&mut launched).is_none());
        assert!(matches!(launched, std::borrow::Cow::Borrowed(_)));
        assert_eq!(launched.model_path, stored.model_path);
        assert!(launched.role == "worker" && launched.model_path.is_some());
        assert!(configured_model_unavailable(&stored).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_model_or_a_withdrawn_consent_is_never_reported_as_unavailable() {
        let observer = NodeConfig {
            role: "observer".into(),
            model_path: None,
            ..NodeConfig::default()
        };
        let mut launched = effective_launch_config_for_ram(&observer, 16);
        assert!(drop_unavailable_model(&mut launched).is_none());
        assert!(matches!(launched, std::borrow::Cow::Borrowed(_)));

        let dir = test_dir("withdrawn");
        let withdrawn = NodeConfig {
            compute_consent: Some(false),
            ..consenting_worker(&dir.join("standard.gguf"))
        };
        let mut launched = effective_launch_config_for_ram(&withdrawn, 16);
        assert!(drop_unavailable_model(&mut launched).is_none());
        assert_eq!(launched.model_path, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_model_warning_shortens_the_home_directory() {
        let home = paths::home_dir();
        if !home.is_absolute() || home.parent().is_none() {
            return;
        }
        let missing = home.join(format!(
            ".arc-model-preflight-{}-{}.gguf",
            std::process::id(),
            uuid_like()
        ));
        let preflight = ModelPreflight::check(&missing).expect("missing model is reported");
        assert_eq!(preflight.reason, ModelUnavailableReason::NotFound);
        let message = preflight.log_message();
        assert!(message.contains("~"), "{message}");
        assert!(
            !message.contains(&home.display().to_string()),
            "the warning must not carry the home directory: {message}"
        );
    }
}

#[cfg(test)]
mod keep_awake_flag_tests {
    use super::*;

    #[test]
    fn only_a_worker_whose_user_turned_it_on_keeps_the_computer_awake() {
        let worker = NodeConfig {
            role: "worker".into(),
            model_path: Some("/m.gguf".into()),
            ..NodeConfig::default()
        };
        assert!(
            !keep_awake_during_jobs_requested(&worker),
            "off unless the user turned it on"
        );
        let on = NodeConfig {
            prevent_sleep_during_jobs: Some(true),
            ..worker
        };
        assert!(keep_awake_during_jobs_requested(&on));
        let observer = NodeConfig {
            role: "observer".into(),
            ..on.clone()
        };
        assert!(!keep_awake_during_jobs_requested(&observer));
        let no_model = NodeConfig {
            model_path: None,
            ..on
        };
        assert!(!keep_awake_during_jobs_requested(&no_model));
    }
}

#[cfg(test)]
mod managed_shard_launch_tests {
    use super::*;
    use crate::store::Store;

    const TEST_COORDINATOR_ID: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";
    const TEST_TRANSACTION_DOMAIN: &str =
        "2222222222222222222222222222222222222222222222222222222222222222";
    const TEST_EXPECTED_MODEL_ID: &str =
        "3333333333333333333333333333333333333333333333333333333333333333";

    fn valid_test_pin() -> PinnedShardCoordinator {
        PinnedShardCoordinator {
            coordinator_url: "https://coordinator.example.invalid",
            coordinator_id: TEST_COORDINATOR_ID,
            transaction_domain: TEST_TRANSACTION_DOMAIN,
            expected_model_id: TEST_EXPECTED_MODEL_ID,
            allow_insecure_for_loopback: false,
        }
    }

    fn consenting_worker(model: &str, worker_threads: Option<u32>) -> NodeConfig {
        NodeConfig {
            role: "worker".into(),
            model_path: Some(model.into()),
            compute_consent: Some(true),
            prevent_sleep_during_jobs: Some(true),
            worker_threads,
            ..NodeConfig::default()
        }
    }

    fn build_launch_args_and_env(
        config: &NodeConfig,
        mode: &ManagedComputeLaunchMode,
        resolved: &ResolvedComputeLaunch,
        logical_cores: u32,
    ) -> (Vec<String>, Option<String>, Vec<String>) {
        let mut cmd = Command::new("arc-node-not-executed");
        if let Some(n) = resolve_launch_worker_threads(config, mode, logical_cores) {
            cmd.env("RAYON_NUM_THREADS", n.to_string());
            cmd.arg("--threads").arg(n.to_string());
        }
        configure_node_process(&mut cmd);
        if keep_awake_during_jobs_for_mode(config, mode) {
            cmd.arg("--prevent-sleep-during-jobs");
        }
        append_compute_launch_args_for_launch(&mut cmd, config, resolved);
        let std_cmd = cmd.as_std();
        let args = std_cmd
            .get_args()
            .map(|arg| arg.to_str().unwrap().to_owned())
            .collect();
        let rayon_env = std_cmd
            .get_envs()
            .find(|(k, _)| *k == "RAYON_NUM_THREADS")
            .and_then(|(_, v)| v.map(|value| value.to_str().unwrap().to_owned()));
        let removed_envs = std_cmd
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(key, _)| key.to_str().unwrap().to_owned())
            .collect();
        (args, rayon_env, removed_envs)
    }

    fn build_args_and_rayon_env(
        config: &NodeConfig,
        mode: &ManagedComputeLaunchMode,
        logical_cores: u32,
    ) -> (Vec<String>, Option<String>) {
        let resolved = resolve_binary_launch_capabilities_with(
            Path::new("/tmp/modern-arc-node"),
            mode,
            false,
            |_| true,
        )
        .unwrap();
        let (args, rayon_env, removed_envs) =
            build_launch_args_and_env(config, mode, &resolved, logical_cores);
        for &var in INHERITED_UNMANAGED_NODE_ENV_VARS {
            assert!(
                removed_envs.iter().any(|removed| removed == var),
                "managed launch must scrub inherited {var}"
            );
        }
        (args, rayon_env)
    }

    #[test]
    fn absent_pin_preserves_whole_worker_byte_for_byte() {
        let config = consenting_worker("/models/standard.gguf", None);
        let mode = resolve_managed_compute_launch_mode(
            &config,
            16 * crate::hardware::GIB,
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(mode, ManagedComputeLaunchMode::FullIntegerWorker);
        let (args, rayon_env) = build_args_and_rayon_env(&config, &mode, 8);
        assert!(rayon_env.is_none());
        assert!(!args.iter().any(|a| a == "--threads"));
        assert!(!args.iter().any(|a| a == "--community-shard-worker"));
        assert!(args.iter().any(|a| a == "--community-mode"));
        assert!(args.iter().any(|a| a == "--full-integer-worker"));
        assert!(args.iter().any(|a| a == "--community-rpc-url"));
        assert!(args.iter().any(|a| a == "--prevent-sleep-during-jobs"));
    }

    #[test]
    fn production_pin_activates_shards_on_the_recovered_network_and_preserves_opt_outs() {
        let pin = PRODUCTION_SHARD_COORDINATOR
            .expect("release must activate its verified shard coordinator");
        pin.validate().unwrap();
        assert!(!pin.allow_insecure_for_loopback);
        let network: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/frontend/arc-network.json"))
                .unwrap();
        assert_eq!(
            network["checkpoint"]["recoveryDomain"].as_str(),
            Some(pin.transaction_domain)
        );
        assert!(network["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["region"] == "sgp"
                && source["enabled"] == true
                && source["baseUrl"] == pin.coordinator_url));
        let mut config = consenting_worker("/models/standard.gguf", None);
        let mode = resolve_managed_compute_launch_mode(
            &config,
            16 * crate::hardware::GIB,
            false,
            None,
            Some(pin),
        )
        .unwrap();
        assert!(matches!(
            mode,
            ManagedComputeLaunchMode::CommunityShardWorker { .. }
        ));
        let (args, threads) = build_args_and_rayon_env(&config, &mode, 8);
        assert_eq!(threads.as_deref(), Some("1"));
        for (flag, expected) in [
            ("--community-shard-coordinator-url", pin.coordinator_url),
            ("--community-shard-coordinator-id", pin.coordinator_id),
            (
                "--community-shard-transaction-domain",
                pin.transaction_domain,
            ),
            ("--community-shard-expected-model-id", pin.expected_model_id),
        ] {
            assert!(args
                .windows(2)
                .any(|pair| pair[0] == flag && pair[1] == expected));
        }
        assert!(!args.iter().any(|arg| arg == "--full-integer-worker"));
        assert_eq!(
            resolve_managed_compute_launch_mode(
                &config,
                16 * crate::hardware::GIB,
                true,
                None,
                Some(pin)
            )
            .unwrap(),
            ManagedComputeLaunchMode::Observer
        );
        config.compute_consent = Some(false);
        assert_eq!(
            resolve_managed_compute_launch_mode(
                &config,
                16 * crate::hardware::GIB,
                false,
                None,
                Some(pin)
            )
            .unwrap(),
            ManagedComputeLaunchMode::Observer
        );
    }

    #[test]
    fn consenting_worker_chooses_partial_shards_with_visible_memory_budget_and_thread_policy() {
        let pin = valid_test_pin();
        let visible_14_gib = 14 * crate::hardware::GIB;
        assert_eq!(crate::hardware::nominal_ram_gb(visible_14_gib), 16);
        let config = consenting_worker("/models/standard.gguf", None);
        let effective = effective_launch_config_for_ram(&config, 16);
        let mode =
            resolve_managed_compute_launch_mode(&effective, visible_14_gib, false, None, Some(pin))
                .unwrap();
        assert_eq!(
            mode,
            ManagedComputeLaunchMode::CommunityShardWorker {
                pin,
                max_working_set_bytes: 7 * crate::hardware::GIB,
            }
        );
        let (args, rayon_env) = build_args_and_rayon_env(&effective, &mode, 8);
        assert_eq!(rayon_env.as_deref(), Some("1"));
        assert_eq!(
            args,
            vec![
                "--threads",
                "1",
                "--prevent-sleep-during-jobs",
                "--community-shard-worker",
                "--community-shard-coordinator-url",
                "https://coordinator.example.invalid",
                "--community-shard-coordinator-id",
                TEST_COORDINATOR_ID,
                "--community-shard-transaction-domain",
                TEST_TRANSACTION_DOMAIN,
                "--community-shard-expected-model-id",
                TEST_EXPECTED_MODEL_ID,
                "--community-shard-max-working-set-bytes",
                &(7 * crate::hardware::GIB).to_string(),
                "--model",
                "/models/standard.gguf",
            ]
        );
        assert!(!args.iter().any(|a| a == "--full-integer-worker"));
        assert!(!args.iter().any(|a| a == "--community-mode"));
        assert!(!args.iter().any(|a| a == "--community-rpc-url"));

        let override_cfg = consenting_worker("/models/standard.gguf", Some(3));
        assert_eq!(
            resolve_launch_worker_threads(&override_cfg, &mode, 8),
            Some(3)
        );
        let clamped_cfg = consenting_worker("/models/standard.gguf", Some(96));
        assert_eq!(
            resolve_launch_worker_threads(&clamped_cfg, &mode, 4),
            Some(4)
        );
    }

    #[test]
    fn withdrawn_consent_and_observer_never_enter_shard_mode_and_store_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let stored = NodeConfig {
            compute_consent: Some(false),
            ..consenting_worker("/models/standard.gguf", None)
        };
        Store {
            config: Some(stored.clone()),
            ..Store::default()
        }
        .save_to(dir.path())
        .unwrap();
        let before = std::fs::read(dir.path().join("store.json")).unwrap();
        let reopened = Store::load_from(dir.path()).config.unwrap();
        let effective = effective_launch_config_for_ram(&reopened, 16);
        let mode = resolve_managed_compute_launch_mode(
            &effective,
            16 * crate::hardware::GIB,
            false,
            None,
            Some(valid_test_pin()),
        )
        .unwrap();
        assert_eq!(mode, ManagedComputeLaunchMode::Observer);
        let (args, rayon_env) = build_args_and_rayon_env(&effective, &mode, 8);
        assert_eq!(args, vec!["--no-community", "--no-model-autodiscovery"]);
        assert!(rayon_env.is_none());
        assert_eq!(
            std::fs::read(dir.path().join("store.json")).unwrap(),
            before
        );
    }

    #[test]
    fn invalid_pins_low_visible_memory_and_old_binary_fail_closed_without_whole_fallback() {
        let config = consenting_worker("/models/standard.gguf", None);
        let bad_pins = [
            PinnedShardCoordinator {
                coordinator_url: "http://coordinator.example.invalid",
                ..valid_test_pin()
            },
            PinnedShardCoordinator {
                coordinator_url: "http://coordinator.example.invalid",
                allow_insecure_for_loopback: true,
                ..valid_test_pin()
            },
            PinnedShardCoordinator {
                coordinator_id: "0000000000000000000000000000000000000000000000000000000000000000",
                ..valid_test_pin()
            },
            PinnedShardCoordinator {
                expected_model_id: "ABCD",
                ..valid_test_pin()
            },
        ];
        for bad_pin in bad_pins {
            assert!(resolve_managed_compute_launch_mode(
                &config,
                16 * crate::hardware::GIB,
                false,
                None,
                Some(bad_pin),
            )
            .is_err());
        }
        for visible in [
            0,
            4 * crate::hardware::GIB,
            4 * crate::hardware::GIB + 256 * 1024 * 1024,
        ] {
            assert!(resolve_managed_compute_launch_mode(
                &config,
                visible,
                false,
                None,
                Some(valid_test_pin()),
            )
            .is_err());
        }
        let shard_mode = ManagedComputeLaunchMode::CommunityShardWorker {
            pin: valid_test_pin(),
            max_working_set_bytes: 7 * crate::hardware::GIB,
        };
        let err = resolve_binary_launch_capabilities_with(
            Path::new("/tmp/old-arc-node"),
            &shard_mode,
            false,
            |flag| flag == "--full-integer-worker" || flag == "--community-rpc-url",
        )
        .unwrap_err();
        assert!(err.to_string().contains("update arc-node"));
        for &missing in REQUIRED_COMMUNITY_SHARD_WORKER_FLAGS {
            let error = resolve_binary_launch_capabilities_with(
                Path::new("/tmp/incomplete-shard-node"),
                &shard_mode,
                false,
                |flag| flag != missing,
            )
            .unwrap_err();
            assert!(error.to_string().contains(missing));
            assert!(error.to_string().contains("update arc-node"));
        }
    }

    #[test]
    fn recovery_launch_is_observer_only_and_rollback_preserves_captured_whole_plan() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let canonical_data_dir = data_dir.canonicalize().unwrap();
        let keyfile = dir.path().join("validator.key");
        let binary = dir.path().join("arc-node");
        let seeds = dir.path().join("seeds.txt");
        let genesis = dir.path().join("genesis.toml");
        for file in [&keyfile, &binary, &seeds, &genesis] {
            std::fs::write(file, b"fixture").unwrap();
        }
        let config = NodeConfig {
            data_dir: canonical_data_dir.to_string_lossy().into_owned(),
            ..consenting_worker("/models/standard.gguf", None)
        };
        let resources = TestnetResources {
            seeds_file: Some(seeds),
            genesis_file: Some(genesis),
        };
        let captured_whole =
            ManagedLaunchPlan::capture(&config, &keyfile, &binary, &resources).unwrap();
        assert_eq!(
            captured_whole.compute_mode,
            ManagedComputeLaunchMode::FullIntegerWorker
        );
        let lock = ManagedLifecycleLock {
            data_dir: canonical_data_dir,
            owner_lock: ManagedLifecycleOwnerLock::acquire(tempfile::tempfile().unwrap()).unwrap(),
            namespace_guard: None,
            namespace_prepared: true,
            session_nonce: Some([0x55; 32]),
        };
        captured_whole.verify(&lock).unwrap();

        let rollback_mode = resolve_managed_compute_launch_mode(
            &config,
            16 * crate::hardware::GIB,
            false,
            Some(&captured_whole.compute_mode),
            Some(valid_test_pin()),
        )
        .unwrap();
        assert_eq!(rollback_mode, ManagedComputeLaunchMode::FullIntegerWorker);

        let recovery_mode = resolve_managed_compute_launch_mode(
            &config,
            16 * crate::hardware::GIB,
            true,
            Some(&captured_whole.compute_mode),
            Some(valid_test_pin()),
        )
        .unwrap();
        assert_eq!(recovery_mode, ManagedComputeLaunchMode::Observer);
        let legacy_recovery =
            resolve_binary_launch_capabilities_with(&binary, &recovery_mode, true, |_| false)
                .unwrap();
        assert_eq!(
            legacy_recovery,
            ResolvedComputeLaunch::Observer(
                ObserverIsolationCapabilities::LegacyDurabilityRecovery {
                    supports_no_community: false,
                    supports_no_model_autodiscovery: false,
                }
            )
        );
        let warning = legacy_recovery
            .legacy_recovery_warning(&binary)
            .expect("legacy recovery without isolation flags must report residual limits");
        assert!(warning.contains("--no-community"), "{warning}");
        assert!(warning.contains("--no-model-autodiscovery"), "{warning}");
        let (recovery_args, _, removed_envs) =
            build_launch_args_and_env(&config, &recovery_mode, &legacy_recovery, 8);
        assert!(recovery_args.is_empty());
        assert!(removed_envs
            .iter()
            .any(|var| var == "ARC_COMMUNITY_RPC_URLS"));
        assert!(removed_envs.iter().any(|var| var == "ARC_MODEL_URL"));
    }

    #[test]
    fn observer_isolation_covers_opt_out_low_ram_and_unavailable_model() {
        let dir = tempfile::tempdir().unwrap();
        let missing_model = dir.path().join("missing.gguf");
        let unreadable_model_dir = dir.path().join("directory-not-model.gguf");
        std::fs::create_dir(&unreadable_model_dir).unwrap();

        let opt_out = NodeConfig {
            compute_consent: Some(false),
            ..consenting_worker("/models/standard.gguf", None)
        };
        let low_ram = consenting_worker("/models/standard.gguf", None);
        let missing_cfg = consenting_worker(&missing_model.to_string_lossy(), None);
        let unreadable_cfg = consenting_worker(&unreadable_model_dir.to_string_lossy(), None);

        let cases = [
            ("opt-out", opt_out, 16u64),
            ("low-ram", low_ram, 8u64),
            ("missing-model", missing_cfg, 16u64),
            ("unreadable-model", unreadable_cfg, 16u64),
        ];
        for (label, stored, ram_gb) in cases {
            let mut effective = effective_launch_config_for_ram(&stored, ram_gb);
            let _ = drop_unavailable_model(&mut effective);
            let mode = resolve_managed_compute_launch_mode(
                &effective,
                ram_gb * crate::hardware::GIB,
                false,
                None,
                Some(valid_test_pin()),
            )
            .unwrap();
            assert_eq!(mode, ManagedComputeLaunchMode::Observer, "{label}");
            let resolved = resolve_binary_launch_capabilities_with(
                Path::new("/tmp/modern-arc-node"),
                &mode,
                false,
                |flag| REQUIRED_OBSERVER_ISOLATION_FLAGS.contains(&flag),
            )
            .unwrap();
            assert_eq!(
                resolved,
                ResolvedComputeLaunch::Observer(ObserverIsolationCapabilities::Guarded),
                "{label}"
            );
            assert!(resolved
                .legacy_recovery_warning(Path::new("/tmp/modern-arc-node"))
                .is_none());
            let (args, rayon_env, removed_envs) =
                build_launch_args_and_env(&effective, &mode, &resolved, 8);
            assert_eq!(
                args,
                vec!["--no-community", "--no-model-autodiscovery"],
                "{label}"
            );
            assert!(rayon_env.is_none(), "{label}");
            assert!(
                removed_envs
                    .iter()
                    .any(|var| var == "ARC_COMMUNITY_RPC_URLS"),
                "{label}"
            );
            assert!(
                removed_envs.iter().any(|var| var == "ARC_MODEL_URL"),
                "{label}"
            );
        }
    }

    #[test]
    fn ordinary_observer_fails_closed_on_missing_guard_and_workers_skip_observer_probes() {
        let binary = Path::new("/tmp/arc-node");
        for missing in ["--no-community", "--no-model-autodiscovery", "both"] {
            let error = resolve_binary_launch_capabilities_with(
                binary,
                &ManagedComputeLaunchMode::Observer,
                false,
                |flag| match missing {
                    "both" => false,
                    other => flag != other,
                },
            )
            .expect_err("ordinary observer must fail closed when isolation flags are unsupported");
            let text = error.to_string();
            assert!(text.contains("update arc-node"), "{text}");
            match missing {
                "both" => {
                    assert!(text.contains("--no-community"), "{text}");
                    assert!(text.contains("--no-model-autodiscovery"), "{text}");
                }
                flag => assert!(text.contains(flag), "{text}"),
            }
        }

        let mut whole_probed = Vec::new();
        let whole_resolved = resolve_binary_launch_capabilities_with(
            binary,
            &ManagedComputeLaunchMode::FullIntegerWorker,
            false,
            |flag| {
                whole_probed.push(flag.to_string());
                flag == "--community-rpc-url" || flag == "--full-integer-worker"
            },
        )
        .unwrap();
        assert_eq!(whole_resolved, ResolvedComputeLaunch::FullIntegerWorker);
        assert_eq!(
            whole_probed,
            vec!["--community-rpc-url", "--full-integer-worker"]
        );

        let mut shard_probed = Vec::new();
        let shard_mode = ManagedComputeLaunchMode::CommunityShardWorker {
            pin: valid_test_pin(),
            max_working_set_bytes: 7 * crate::hardware::GIB,
        };
        let shard_resolved =
            resolve_binary_launch_capabilities_with(binary, &shard_mode, false, |flag| {
                shard_probed.push(flag.to_string());
                REQUIRED_COMMUNITY_SHARD_WORKER_FLAGS.contains(&flag)
            })
            .unwrap();
        assert!(matches!(
            shard_resolved,
            ResolvedComputeLaunch::CommunityShardWorker { .. }
        ));
        assert!(
            !shard_probed
                .iter()
                .any(|flag| flag == "--no-community" || flag == "--no-model-autodiscovery"),
            "partial-shard worker must not issue spurious observer flag probes: {shard_probed:?}"
        );

        let worker_cfg = consenting_worker("/models/standard.gguf", None);
        let (whole_args, _, whole_removed) = build_launch_args_and_env(
            &worker_cfg,
            &ManagedComputeLaunchMode::FullIntegerWorker,
            &whole_resolved,
            8,
        );
        assert!(whole_args.iter().any(|arg| arg == "--community-rpc-url"));
        assert!(whole_args.iter().any(|arg| arg == "--full-integer-worker"));
        assert!(!whole_args.iter().any(|arg| arg == "--no-community"));
        assert!(!whole_args
            .iter()
            .any(|arg| arg == "--no-model-autodiscovery"));
        assert!(whole_removed
            .iter()
            .any(|var| var == "ARC_COMMUNITY_RPC_URLS"));
        assert!(whole_removed.iter().any(|var| var == "ARC_MODEL_URL"));

        let (shard_args, _, shard_removed) =
            build_launch_args_and_env(&worker_cfg, &shard_mode, &shard_resolved, 8);
        assert!(shard_args
            .iter()
            .any(|arg| arg == "--community-shard-worker"));
        assert!(!shard_args.iter().any(|arg| arg == "--community-rpc-url"));
        assert!(!shard_args.iter().any(|arg| arg == "--no-community"));
        assert!(!shard_args
            .iter()
            .any(|arg| arg == "--no-model-autodiscovery"));
        assert!(shard_removed
            .iter()
            .any(|var| var == "ARC_COMMUNITY_RPC_URLS"));
        assert!(shard_removed.iter().any(|var| var == "ARC_MODEL_URL"));
    }

    #[test]
    fn legacy_durability_recovery_retains_supported_no_community_and_reports_residual_limit() {
        let binary = Path::new("/tmp/captured-v0828-arc-node");
        let config = consenting_worker("/models/standard.gguf", None);

        let v0828_recovery = resolve_binary_launch_capabilities_with(
            binary,
            &ManagedComputeLaunchMode::Observer,
            true,
            |flag| flag == "--no-community",
        )
        .unwrap();
        assert_eq!(
            v0828_recovery,
            ResolvedComputeLaunch::Observer(
                ObserverIsolationCapabilities::LegacyDurabilityRecovery {
                    supports_no_community: true,
                    supports_no_model_autodiscovery: false,
                }
            )
        );
        let warning = v0828_recovery
            .legacy_recovery_warning(binary)
            .expect("captured v0.8.28 recovery must warn about missing --no-model-autodiscovery");
        assert!(warning.contains("--no-model-autodiscovery"), "{warning}");
        assert!(!warning.contains("--no-community"), "{warning}");
        assert!(
            warning.contains("residual legacy default-path model auto-discovery"),
            "{warning}"
        );
        let (args, rayon_env, removed_envs) = build_launch_args_and_env(
            &config,
            &ManagedComputeLaunchMode::Observer,
            &v0828_recovery,
            8,
        );
        assert_eq!(args, vec!["--no-community"]);
        assert!(rayon_env.is_none());
        assert!(removed_envs
            .iter()
            .any(|var| var == "ARC_COMMUNITY_RPC_URLS"));
        assert!(removed_envs.iter().any(|var| var == "ARC_MODEL_URL"));

        let modern_recovery = resolve_binary_launch_capabilities_with(
            binary,
            &ManagedComputeLaunchMode::Observer,
            true,
            |flag| REQUIRED_OBSERVER_ISOLATION_FLAGS.contains(&flag),
        )
        .unwrap();
        assert_eq!(
            modern_recovery,
            ResolvedComputeLaunch::Observer(ObserverIsolationCapabilities::Guarded)
        );
        assert!(modern_recovery.legacy_recovery_warning(binary).is_none());
        let (modern_args, _, _) = build_launch_args_and_env(
            &config,
            &ManagedComputeLaunchMode::Observer,
            &modern_recovery,
            8,
        );
        assert_eq!(
            modern_args,
            vec!["--no-community", "--no-model-autodiscovery"]
        );
    }

    #[test]
    fn direct_mode_resolution_respects_withdrawn_consent_and_rechecks_resume_memory() {
        let withdrawn = NodeConfig {
            compute_consent: Some(false),
            ..consenting_worker("/models/standard.gguf", None)
        };
        assert_eq!(
            resolve_managed_compute_launch_mode(
                &withdrawn,
                16 * crate::hardware::GIB,
                false,
                None,
                Some(valid_test_pin())
            )
            .unwrap(),
            ManagedComputeLaunchMode::Observer
        );
        let config = consenting_worker("/models/standard.gguf", None);
        let captured = ManagedComputeLaunchMode::CommunityShardWorker {
            pin: valid_test_pin(),
            max_working_set_bytes: 8 * crate::hardware::GIB,
        };
        let error = resolve_managed_compute_launch_mode(
            &config,
            12 * crate::hardware::GIB,
            false,
            Some(&captured),
            Some(valid_test_pin()),
        )
        .unwrap_err();
        assert!(error.to_string().contains("current visible memory"));
    }
}
