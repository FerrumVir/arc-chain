use std::ffi::OsString;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
#[cfg(unix)]
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
#[cfg(windows)]
use arc_crypto::secret_file::{DesktopShutdownLifecycleState, desktop_shutdown_lifecycle_state};

#[cfg(unix)]
use crate::archive;
use crate::archive::ArchiveSummary;
use crate::argv::{LegacyInvocation, LegacyKind};
use crate::consent::{self, Compute, ComputeEnrollment, WorkerModePreference};
use crate::exit::{self, EX_OK};
use crate::fetch::{self, Fetcher};
use crate::hashing;
use crate::launch::{self, LaunchPlan};
use crate::layout::{self, BRIDGE_DIR_NAME, Layout};
use crate::logging::{Log, unix_now};
use crate::manifest;
use crate::pins::{
    GENESIS_NAME, MANIFEST_NAME, MANIFEST_SIGNATURE_NAME, Pins, Platform, SEEDS_NAME,
    parse_version, version_at_least,
};
use crate::release::{self, VerifiedRelease};
use crate::shard_policy::{self, MemoryProbeError, WorkerLaunchRole};
#[cfg(windows)]
use crate::shutdown_control::{self, DesktopShutdownControl};
use crate::sshsig;
use crate::state::{self, BridgeState, STATE_SCHEMA};

pub const MODEL_DISK_MARGIN_BYTES: u64 = 512 * 1024 * 1024;
pub(crate) const PREPARE_MODEL_SUBCOMMAND: &str = "--legacy-bridge-prepare-model";
pub(crate) const DESKTOP_SUPERVISOR_SUBCOMMAND: &str = "--legacy-bridge-supervise-desktop";

const MAX_PREP_ATTEMPTS: u32 = 3;
const PREP_RETRY_BACKOFFS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(15)];
const PREP_RETRY_COOLDOWN: Duration = Duration::from_secs(20 * 60);
const SUPERVISOR_POLL_INTERVAL: Duration = Duration::from_millis(50);
const OBSERVER_GRACEFUL_DRAIN_TIMEOUT: Duration = Duration::from_secs(20);
#[cfg(unix)]
const OBSERVER_DROP_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const PREP_CHILD_TERMINATE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(unix)]
const PREP_CHILD_TERM_GRACE: Duration = Duration::from_millis(250);

pub(crate) struct ActivationContext<'a> {
    pub layout: &'a Layout,
    pub invocation: &'a LegacyInvocation,
    pub pins: &'a Pins,
    pub release: &'a VerifiedRelease,
    pub archived: &'a ArchiveSummary,
    pub address: &'a str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrepareOutcome {
    AlreadyVerified(PathBuf),
    ReusedExisting(PathBuf),
    Downloaded(PathBuf),
    SkippedOptOut,
    Busy,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SupervisorOutcome {
    Exit(i32),
    Promote {
        plan: Box<LaunchPlan>,
        role: WorkerLaunchRole,
    },
}

enum ObserverDrainOutcome {
    Exited(ExitStatus),
    StoppedWhileDraining(Option<ExitStatus>),
    TimedOut,
}

enum PostPrepResolution {
    OptedOut,
    StayObserver(String),
    RetryableFailure(String),
    Ready {
        plan: LaunchPlan,
        role: WorkerLaunchRole,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PrepAdmission {
    Allow,
    OptedOut,
    StayObserver(String),
    ConfigError(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrepRetryPolicy {
    BurstOnly,
    BurstThenCooldown,
}

struct PrepRetryState {
    burst_attempt: u32,
    total_attempt: u32,
    next_retry_at: Option<Instant>,
}

impl PrepRetryState {
    fn initial() -> Self {
        Self {
            burst_attempt: 1,
            total_attempt: 1,
            next_retry_at: Some(Instant::now()),
        }
    }
}

#[derive(Debug)]
enum PrepSpawnError {
    Retryable(io::Error),
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    FatalCleanup(anyhow::Error),
}

#[cfg(unix)]
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

#[cfg(unix)]
extern "C" fn handle_stop_signal(signal: libc::c_int) {
    STOP_SIGNAL.store(signal, Ordering::SeqCst);
}

#[cfg(unix)]
struct SignalGuard {
    prev_term: libc::sigaction,
    prev_int: libc::sigaction,
    installed: bool,
}

#[cfg(unix)]
impl SignalGuard {
    fn install() -> io::Result<Self> {
        STOP_SIGNAL.store(0, Ordering::SeqCst);
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let handler: extern "C" fn(libc::c_int) = handle_stop_signal;
        action.sa_sigaction = (handler as *const ()).addr();
        action.sa_flags = 0;
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
        }
        let mut prev_term: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut prev_int: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut prev_term) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::sigaction(libc::SIGINT, &action, &mut prev_int) } != 0 {
            let error = io::Error::last_os_error();
            unsafe {
                libc::sigaction(libc::SIGTERM, &prev_term, std::ptr::null_mut());
            }
            return Err(error);
        }
        Ok(Self {
            prev_term,
            prev_int,
            installed: true,
        })
    }
}

#[cfg(unix)]
impl Drop for SignalGuard {
    fn drop(&mut self) {
        if self.installed {
            unsafe {
                libc::sigaction(libc::SIGTERM, &self.prev_term, std::ptr::null_mut());
                libc::sigaction(libc::SIGINT, &self.prev_int, std::ptr::null_mut());
            }
            self.installed = false;
        }
    }
}

#[cfg(unix)]
fn stop_signal_received() -> Option<i32> {
    let signal = STOP_SIGNAL.load(Ordering::SeqCst);
    (signal != 0).then_some(signal)
}

#[cfg(not(unix))]
fn stop_signal_received() -> Option<i32> {
    None
}

#[cfg(unix)]
fn spawn_stop_on_stdin_eof_thread() -> io::Result<()> {
    std::thread::Builder::new()
        .name("bridge-desktop-parent-watch".to_string())
        .spawn(|| {
            use std::io::Read;
            let mut stdin = io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        STOP_SIGNAL.store(libc::SIGTERM, Ordering::SeqCst);
                        return;
                    }
                    Ok(_) => {}
                }
            }
        })
        .map(|_| ())
}

#[cfg(unix)]
pub(crate) fn available_disk_bytes(dir: &Path) -> io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stats) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    let block_size = if stats.f_frsize > 0 {
        stats.f_frsize as u64
    } else {
        stats.f_bsize as u64
    };
    #[allow(clippy::unnecessary_cast)]
    let available_blocks = stats.f_bavail as u64;
    Ok(available_blocks.saturating_mul(block_size))
}

#[cfg(windows)]
pub(crate) fn available_disk_bytes(dir: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_available: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free_available)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn available_disk_bytes(_dir: &Path) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "disk space check is not supported on this platform",
    ))
}

pub fn required_download_bytes(
    total_size: u64,
    existing_partial_bytes: u64,
    margin_bytes: u64,
) -> u64 {
    total_size
        .saturating_sub(existing_partial_bytes.min(total_size))
        .saturating_add(margin_bytes)
}

fn ensure_absent_or_regular_file(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                return Err(exit::refused(format!(
                    "{} must be a regular file, not a symlink or directory",
                    path.display()
                )));
            }
            Ok(Some(metadata.len()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

pub(crate) fn check_download_disk_space_with(
    dir: &Path,
    total_size: u64,
    partial: &Path,
    margin_bytes: u64,
    disk_probe: impl FnOnce(&Path) -> io::Result<u64>,
) -> Result<()> {
    let existing_partial = match ensure_absent_or_regular_file(partial)? {
        Some(len) if len <= total_size => len,
        Some(_) | None => 0,
    };
    let required = required_download_bytes(total_size, existing_partial, margin_bytes);
    let available = disk_probe(dir).map_err(|error| {
        exit::unavailable(format!(
            "cannot inspect free disk space in {}: {error}",
            dir.display()
        ))
    })?;
    if available < required {
        return Err(exit::unavailable(format!(
            "not enough free disk space in {} to download the pinned model ({available} bytes available, {required} bytes required)",
            dir.display()
        )));
    }
    Ok(())
}

fn try_reuse_existing_candidates(
    layout: &Layout,
    pins: &Pins,
    candidates: &[PathBuf],
    log: &mut Log,
) -> Result<Option<PrepareOutcome>> {
    for candidate in candidates {
        if consent::enrollment(layout)? == ComputeEnrollment::ExplicitOptOut {
            return Ok(Some(PrepareOutcome::SkippedOptOut));
        }
        let Ok(metadata) = fs::symlink_metadata(candidate) else {
            continue;
        };
        if metadata.file_type().is_symlink()
            || !metadata.file_type().is_file()
            || metadata.len() != pins.model.size
        {
            continue;
        }
        match consent::verify_and_record_model(layout, pins, candidate, |_| {}) {
            Ok(()) => {
                if consent::enrollment(layout)? == ComputeEnrollment::ExplicitOptOut {
                    return Ok(Some(PrepareOutcome::SkippedOptOut));
                }
                let canonical = layout::canonical_or_lexical(candidate);
                log.info(&format!(
                    "verified and reused existing pinned model {}",
                    canonical.display()
                ));
                return Ok(Some(PrepareOutcome::ReusedExisting(canonical)));
            }
            Err(error) => {
                log.warn(&format!(
                    "ignoring existing model candidate {}: {error:#}",
                    candidate.display()
                ));
            }
        }
    }
    Ok(None)
}

pub(crate) fn prepare_model_once_with(
    layout: &Layout,
    pins: &Pins,
    candidates: &[PathBuf],
    fetcher: &Fetcher,
    disk_margin_bytes: u64,
    disk_probe: impl FnOnce(&Path) -> io::Result<u64>,
    log: &mut Log,
) -> Result<PrepareOutcome> {
    if consent::enrollment(layout)? == ComputeEnrollment::ExplicitOptOut {
        return Ok(PrepareOutcome::SkippedOptOut);
    }
    let Some(_prep_lock) = layout::try_lock_prep(layout)? else {
        return Ok(PrepareOutcome::Busy);
    };
    if consent::enrollment(layout)? == ComputeEnrollment::ExplicitOptOut {
        return Ok(PrepareOutcome::SkippedOptOut);
    }
    if let Some(existing) = consent::verified_model(layout, pins)? {
        return Ok(PrepareOutcome::AlreadyVerified(existing));
    }
    if let Some(outcome) = try_reuse_existing_candidates(layout, pins, candidates, log)? {
        return Ok(outcome);
    }
    if consent::enrollment(layout)? == ComputeEnrollment::ExplicitOptOut {
        return Ok(PrepareOutcome::SkippedOptOut);
    }

    let models_dir = layout.models_dir();
    layout::ensure_private_dir(&models_dir)?;
    let dest = layout.model_destination(&pins.model.file_name);
    let _ = ensure_absent_or_regular_file(&dest)?;
    let partial = fetch::partial_path(&dest)?;
    check_download_disk_space_with(
        &models_dir,
        pins.model.size,
        &partial,
        disk_margin_bytes,
        disk_probe,
    )?;

    let (_, remote_name) = pins
        .model
        .url
        .rsplit_once('/')
        .ok_or_else(|| anyhow!("the pinned model URL has no file name"))?;
    log.info(&format!(
        "preparing pinned model {} ({} bytes) in {}",
        pins.model.file_name,
        pins.model.size,
        dest.display()
    ));
    fetcher.ensure_file(remote_name, &pins.model.sha256, pins.model.size, &dest, log)?;

    if consent::enrollment(layout)? == ComputeEnrollment::ExplicitOptOut {
        return Ok(PrepareOutcome::SkippedOptOut);
    }
    consent::verify_and_record_model(layout, pins, &dest, |_| {})?;
    let canonical = layout::canonical_or_lexical(&dest);
    log.info(&format!(
        "verified and recorded downloaded pinned model {}",
        canonical.display()
    ));
    Ok(PrepareOutcome::Downloaded(canonical))
}

#[derive(Debug, Default)]
struct PrepareModelArgs {
    node_dir: Option<PathBuf>,
    legacy_data_dir: Option<PathBuf>,
    candidates: Vec<PathBuf>,
    watch_stdin_eof: bool,
}

impl PrepareModelArgs {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut parsed = Self::default();
        let mut index = 0;
        while index < args.len() {
            let arg = args[index]
                .to_str()
                .ok_or_else(|| exit::usage("arguments must be valid UTF-8"))?;
            index += 1;
            match arg {
                "--node-dir" | "--legacy-data-dir" | "--candidate" => {
                    let value = args
                        .get(index)
                        .ok_or_else(|| exit::usage(format!("{arg} needs a value")))?;
                    index += 1;
                    let path = PathBuf::from(value);
                    match arg {
                        "--node-dir" => parsed.node_dir = Some(path),
                        "--legacy-data-dir" => parsed.legacy_data_dir = Some(path),
                        _ => parsed.candidates.push(path),
                    }
                }
                "--watch-stdin-eof" => parsed.watch_stdin_eof = true,
                other => {
                    return Err(exit::usage(format!(
                        "unknown option {other} for {PREPARE_MODEL_SUBCOMMAND}"
                    )));
                }
            }
        }
        Ok(parsed)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct DesktopSupervisorArgs {
    node_dir: Option<PathBuf>,
    legacy_data_dir: Option<PathBuf>,
    rpc: Option<SocketAddr>,
    p2p_port: Option<u16>,
    legacy_model: Option<PathBuf>,
}

impl DesktopSupervisorArgs {
    fn parse(args: &[OsString]) -> Result<Self> {
        let mut parsed = Self::default();
        let mut index = 0;
        while index < args.len() {
            let arg = args[index]
                .to_str()
                .ok_or_else(|| exit::usage("arguments must be valid UTF-8"))?;
            index += 1;
            match arg {
                "--node-dir" | "--legacy-data-dir" | "--rpc" | "--p2p-port" | "--legacy-model" => {
                    let value = args
                        .get(index)
                        .ok_or_else(|| exit::usage(format!("{arg} needs a value")))?;
                    index += 1;
                    match arg {
                        "--node-dir" => parsed.node_dir = Some(PathBuf::from(value)),
                        "--legacy-data-dir" => parsed.legacy_data_dir = Some(PathBuf::from(value)),
                        "--legacy-model" => parsed.legacy_model = Some(PathBuf::from(value)),
                        "--rpc" => {
                            let text = value
                                .to_str()
                                .ok_or_else(|| exit::usage("--rpc must be valid UTF-8"))?;
                            let addr: SocketAddr = text.parse().map_err(|_| {
                                exit::usage(format!("invalid --rpc address {text}"))
                            })?;
                            if !addr.ip().is_loopback() || addr.port() == 0 {
                                return Err(exit::refused(
                                    "--rpc must bind a non-zero loopback address",
                                ));
                            }
                            parsed.rpc = Some(addr);
                        }
                        _ => {
                            let text = value
                                .to_str()
                                .ok_or_else(|| exit::usage("--p2p-port must be valid UTF-8"))?;
                            let port: u16 = text
                                .parse()
                                .map_err(|_| exit::usage(format!("invalid --p2p-port {text}")))?;
                            if port == 0 {
                                return Err(exit::usage("--p2p-port must be non-zero"));
                            }
                            parsed.p2p_port = Some(port);
                        }
                    }
                }
                other => {
                    return Err(exit::usage(format!(
                        "unknown option {other} for {DESKTOP_SUPERVISOR_SUBCOMMAND}"
                    )));
                }
            }
        }
        Ok(parsed)
    }
}

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_MANIFEST_SIGNATURE_BYTES: u64 = 64 * 1024;

#[cfg_attr(not(any(unix, windows, test)), allow(dead_code))]
fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("cannot inspect {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(exit::refused(format!(
            "{} must be a regular file, not a symlink or directory",
            path.display()
        )));
    }
    if metadata.len() > max_bytes {
        return Err(exit::refused(format!(
            "{} exceeds its {max_bytes}-byte limit",
            path.display()
        )));
    }
    let file = fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    if !file
        .metadata()
        .with_context(|| format!("cannot inspect {}", path.display()))?
        .is_file()
    {
        return Err(exit::refused(format!(
            "{} must be a regular file",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    if bytes.len() as u64 > max_bytes {
        return Err(exit::refused(format!(
            "{} exceeds its {max_bytes}-byte limit",
            path.display()
        )));
    }
    Ok(bytes)
}

#[cfg_attr(not(any(unix, windows, test)), allow(dead_code))]
fn verify_cached_signed_release(
    releases_dir: &Path,
    tag: &str,
    pins: &Pins,
    platform: Platform,
) -> Result<VerifiedRelease> {
    let version = tag
        .strip_prefix('v')
        .ok_or_else(|| exit::refused(format!("cached release tag {tag:?} must start with 'v'")))?;
    if parse_version(version).is_none()
        || !version_at_least(version, (0, 8, 0))
        || tag.contains('/')
        || tag.contains('\\')
        || tag.contains("..")
    {
        return Err(exit::refused(format!(
            "cached release tag {tag:?} is not a canonical v0.8+ semver tag"
        )));
    }
    let canonical_releases = fs::canonicalize(releases_dir)
        .with_context(|| format!("cannot inspect {}", releases_dir.display()))?;
    let dir = releases_dir.join(tag);
    let dir_meta =
        fs::symlink_metadata(&dir).with_context(|| format!("cannot inspect {}", dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(exit::refused(format!(
            "{} must be a real cached release directory",
            dir.display()
        )));
    }
    let canonical_dir =
        fs::canonicalize(&dir).with_context(|| format!("cannot inspect {}", dir.display()))?;
    if canonical_dir.parent() != Some(canonical_releases.as_path()) {
        return Err(exit::refused(format!(
            "{} is outside {}",
            dir.display(),
            releases_dir.display()
        )));
    }

    let manifest_bytes =
        read_regular_file_bounded(&canonical_dir.join(MANIFEST_NAME), MAX_MANIFEST_BYTES)?;
    let signature_bytes = read_regular_file_bounded(
        &canonical_dir.join(MANIFEST_SIGNATURE_NAME),
        MAX_MANIFEST_SIGNATURE_BYTES,
    )?;
    let signature = String::from_utf8(signature_bytes).map_err(|_| {
        exit::refused(format!(
            "{} is not valid UTF-8",
            canonical_dir.join(MANIFEST_SIGNATURE_NAME).display()
        ))
    })?;
    if tag == pins.node_release.tag {
        ensure!(
            manifest_bytes.len() as u64 == pins.node_release.manifest.size
                && hashing::sha256_bytes(&manifest_bytes) == pins.node_release.manifest.sha256,
            "cached {MANIFEST_NAME} does not match the pinned manifest digest"
        );
        ensure!(
            signature.len() as u64 == pins.node_release.manifest_signature.size
                && hashing::sha256_bytes(signature.as_bytes())
                    == pins.node_release.manifest_signature.sha256,
            "cached {MANIFEST_SIGNATURE_NAME} does not match the pinned signature digest"
        );
    }
    sshsig::verify(
        &signature,
        &manifest_bytes,
        &pins.manifest_signer.namespace,
        &pins.signer_key()?,
    )
    .map_err(|error| {
        exit::refused(format!(
            "cached release manifest {tag} is not owner-signed: {error:#}"
        ))
    })?;
    let parsed_manifest = manifest::parse(&manifest_bytes).map_err(|error| {
        exit::refused(format!(
            "cached signed release manifest {tag} is malformed: {error:#}"
        ))
    })?;
    if parsed_manifest.repository != pins.repository {
        return Err(exit::refused(format!(
            "cached signed release manifest {tag} targets an unexpected repository"
        )));
    }
    if parsed_manifest.tag != tag {
        return Err(exit::refused(format!(
            "cached signed release manifest in {tag} declares tag {}",
            parsed_manifest.tag
        )));
    }
    if tag == pins.node_release.tag {
        parsed_manifest.check_pins(pins).map_err(|error| {
            exit::refused(format!(
                "cached signed release manifest differs from the bridge pins: {error:#}"
            ))
        })?;
    }

    for name in [
        platform.node_asset(),
        platform.cli_asset(),
        GENESIS_NAME,
        SEEDS_NAME,
    ] {
        let expected_sha256 = parsed_manifest.digests.get(name).ok_or_else(|| {
            exit::refused(format!(
                "cached signed release manifest {tag} does not list {name}"
            ))
        })?;
        let asset_path = canonical_dir.join(name);
        let meta = fs::symlink_metadata(&asset_path)
            .with_context(|| format!("cannot inspect {}", asset_path.display()))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err(exit::refused(format!(
                "{} must be a regular file, not a symlink or directory",
                asset_path.display()
            )));
        }
        if tag == pins.node_release.tag {
            let pinned = pins.asset(name)?;
            ensure!(
                meta.len() == pinned.size,
                "cached {name} size {} differs from pinned size {}",
                meta.len(),
                pinned.size
            );
        }
        let actual_sha256 = hashing::sha256_file(&asset_path)
            .with_context(|| format!("cannot hash {}", asset_path.display()))?;
        if actual_sha256 != *expected_sha256 {
            return Err(exit::refused(format!(
                "cached {} digest mismatch for release {tag}",
                asset_path.display()
            )));
        }
    }

    Ok(VerifiedRelease {
        node: canonical_dir.join(platform.node_asset()),
        cli: canonical_dir.join(platform.cli_asset()),
        genesis: canonical_dir.join(GENESIS_NAME),
        seeds: canonical_dir.join(SEEDS_NAME),
        dir: canonical_dir,
    })
}

fn validate_owned_node_dir(root: &Path, node_dir: &Path) -> Result<PathBuf> {
    let nodes_dir = root.join(BRIDGE_DIR_NAME).join("nodes");
    let canonical_nodes = fs::canonicalize(&nodes_dir)
        .with_context(|| format!("cannot inspect {}", nodes_dir.display()))?;
    let meta = fs::symlink_metadata(node_dir)
        .with_context(|| format!("cannot inspect {}", node_dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(exit::refused(format!(
            "{} must be a real bridged node directory",
            node_dir.display()
        )));
    }
    let canonical_node = fs::canonicalize(node_dir)
        .with_context(|| format!("cannot inspect {}", node_dir.display()))?;
    if canonical_node.parent() != Some(canonical_nodes.as_path()) {
        return Err(exit::refused(format!(
            "{} is outside {}",
            node_dir.display(),
            nodes_dir.display()
        )));
    }
    Ok(canonical_node)
}

fn spawn_stdin_eof_watchdog() {
    let _ = std::thread::Builder::new()
        .name("bridge-prep-stdin-watch".to_string())
        .spawn(|| {
            use std::io::Read;
            let mut stdin = io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => std::process::exit(exit::EX_TEMPFAIL),
                    Ok(_) => {}
                }
            }
        });
}

pub(crate) fn run_prepare_model_command(
    launcher: &Path,
    root: &Path,
    args: &[OsString],
) -> Result<i32> {
    let parsed = PrepareModelArgs::parse(args)?;
    let node_dir = parsed
        .node_dir
        .ok_or_else(|| exit::usage("--node-dir is required"))?;
    let legacy_data_dir = parsed
        .legacy_data_dir
        .ok_or_else(|| exit::usage("--legacy-data-dir is required"))?;
    if parsed.watch_stdin_eof {
        spawn_stdin_eof_watchdog();
    }
    let valid_node_dir = validate_owned_node_dir(root, &node_dir)?;
    let layout = layout::from_bound_existing_node(launcher, &valid_node_dir, &legacy_data_dir)?;
    layout::prepare(&layout)?;
    let pins = Pins::embedded().context("the compiled-in bridge pins are invalid")?;
    if !pins.node_release.worker_names_privacy_safe {
        return Ok(EX_OK);
    }
    let (base, _) = pins
        .model
        .url
        .rsplit_once('/')
        .ok_or_else(|| anyhow!("the pinned model URL has no file name"))?;
    let fetcher = Fetcher::https_prefix(base);
    let mut log = Log::with_file(&layout.log_file());
    match prepare_model_once_with(
        &layout,
        &pins,
        &parsed.candidates,
        &fetcher,
        MODEL_DISK_MARGIN_BYTES,
        available_disk_bytes,
        &mut log,
    )? {
        PrepareOutcome::AlreadyVerified(_)
        | PrepareOutcome::ReusedExisting(_)
        | PrepareOutcome::Downloaded(_)
        | PrepareOutcome::SkippedOptOut => Ok(EX_OK),
        PrepareOutcome::Busy => Err(exit::temporary(
            "another model preparation is already running for this node",
        )),
    }
}

pub(crate) fn run_desktop_supervisor_command(
    launcher: &Path,
    root: &Path,
    args: &[OsString],
) -> Result<i32> {
    let parsed = DesktopSupervisorArgs::parse(args)?;
    let node_dir = parsed
        .node_dir
        .ok_or_else(|| exit::usage("--node-dir is required"))?;
    let legacy_data_dir = parsed
        .legacy_data_dir
        .ok_or_else(|| exit::usage("--legacy-data-dir is required"))?;
    let rpc = parsed.rpc.ok_or_else(|| exit::usage("--rpc is required"))?;
    let p2p_port = parsed
        .p2p_port
        .ok_or_else(|| exit::usage("--p2p-port is required"))?;

    #[cfg(not(unix))]
    {
        let _ = (
            launcher,
            root,
            node_dir,
            legacy_data_dir,
            rpc,
            p2p_port,
            parsed.legacy_model,
        );
        Err(exit::refused(
            "desktop pipe-EOF supervisor is only supported on Unix hosts",
        ))
    }

    #[cfg(unix)]
    {
        let valid_node_dir = validate_owned_node_dir(root, &node_dir)?;
        let layout = layout::from_bound_existing_node(launcher, &valid_node_dir, &legacy_data_dir)?;
        if layout.kind != LegacyKind::Desktop {
            return Err(exit::refused(format!(
                "{} is not a bridged desktop node directory",
                valid_node_dir.display()
            )));
        }
        layout::prepare(&layout)?;
        let signal_guard =
            SignalGuard::install().context("cannot install desktop supervisor signal handlers")?;
        spawn_stop_on_stdin_eof_thread()
            .context("cannot start desktop supervisor parent pipe watcher")?;
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }

        let mut log = Log::with_file(&layout.log_file());
        let Some(lock) = layout::lock_cancellable(&layout, Duration::from_secs(60), || {
            stop_signal_received().is_some()
        })?
        else {
            return Ok(EX_OK);
        };
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }
        let pins = Pins::embedded().context("the compiled-in bridge pins are invalid")?;
        let platform = Platform::current()
            .ok_or_else(|| exit::refused("this platform has no v0.8 build to bridge to"))?;
        let invocation = LegacyInvocation {
            kind: LegacyKind::Desktop,
            rpc,
            p2p_port,
            data_dir: layout.legacy_data_dir.clone(),
            seeds_file: None,
            genesis: None,
            model: parsed.legacy_model,
            community_mode: true,
        };
        let archived = archive::ensure(&layout, &mut log)?;
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }
        let release = match verify_cached_signed_release(
            &layout.releases_dir(),
            &pins.node_release.tag,
            &pins,
            platform,
        ) {
            Ok(cached) => cached,
            Err(_) => {
                if stop_signal_received().is_some() {
                    return Ok(EX_OK);
                }
                release::ensure(&layout, &pins, platform, &mut log)?
            }
        };
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }
        release::probe_version(&release.node, &pins.node_release.version)?;
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }
        release::probe_version(&release.cli, &pins.node_release.version)?;
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }
        let address = release::ensure_identity(&layout, &release.cli, &mut log)?;
        if stop_signal_received().is_some() {
            return Ok(EX_OK);
        }

        let ctx = ActivationContext {
            layout: &layout,
            invocation: &invocation,
            pins: &pins,
            release: &release,
            archived: &archived,
            address: &address,
        };
        if consent::enrollment(&layout)? == ComputeEnrollment::ExplicitOptOut {
            let observer_role = WorkerLaunchRole::Observer(
                "the operator turned compute contribution off".to_string(),
            );
            let observer_plan = launch::plan_for_role(
                ctx.layout,
                ctx.invocation,
                ctx.pins,
                ctx.release,
                &observer_role,
            );
            launch::check_autodiscovery(&observer_plan)?;
            if stop_signal_received().is_some() {
                return Ok(EX_OK);
            }
            write_state(
                &ctx,
                &observer_plan,
                observer_role.describe(),
                &mut log,
                true,
            )?;
            let mut observer = OwnedObserverChild::spawn(&observer_plan)
                .with_context(|| format!("could not start {}", observer_plan.program.display()))?;
            drop(lock);
            let code = supervise_promoted_worker(
                &mut observer,
                OBSERVER_GRACEFUL_DRAIN_TIMEOUT,
                SUPERVISOR_POLL_INTERVAL,
                stop_signal_received,
            )?;
            drop(signal_guard);
            return Ok(code);
        }
        let candidates = consent::candidate_model_paths(&layout, &invocation, &pins);
        supervise_in_process_unix(&ctx, &candidates, lock, signal_guard, true, &mut log)
    }
}

#[cfg(unix)]
struct OwnedObserverChild {
    child: Child,
    status: Option<ExitStatus>,
    #[cfg(test)]
    inject_stop_error: Option<String>,
}

#[cfg(unix)]
impl OwnedObserverChild {
    fn spawn(plan: &LaunchPlan) -> io::Result<Self> {
        let mut command = launch::command_for(plan);
        command.stdin(Stdio::null());
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            let parent_pid = unsafe { libc::getpid() };
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        let child = command.spawn()?;
        Ok(Self {
            child,
            status: None,
            #[cfg(test)]
            inject_stop_error: None,
        })
    }

    #[cfg(test)]
    fn id(&self) -> u32 {
        self.child.id()
    }

    #[cfg(test)]
    fn set_inject_stop_error(&mut self, message: impl Into<String>) {
        self.inject_stop_error = Some(message.into());
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        if let Some(status) = self.child.try_wait()? {
            self.status = Some(status);
            return Ok(Some(status));
        }
        Ok(None)
    }

    fn send_sigterm(&self) {
        if self.status.is_some() {
            return;
        }
        if let Some(pid) = libc::pid_t::try_from(self.child.id())
            .ok()
            .filter(|pid| *pid > 0)
        {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }

    fn drain_gracefully_for_promotion(
        &mut self,
        timeout: Duration,
        poll_interval: Duration,
        stop_requested: &impl Fn() -> Option<i32>,
    ) -> Result<ObserverDrainOutcome> {
        if let Some(status) = self
            .try_wait()
            .context("failed to inspect observer process before graceful promotion drain")?
        {
            return Ok(ObserverDrainOutcome::Exited(status));
        }
        self.send_sigterm();
        let started = Instant::now();
        let mut stopped = false;
        loop {
            if stop_requested().is_some() {
                stopped = true;
            }
            if let Some(status) = self
                .try_wait()
                .context("failed to inspect observer process during graceful promotion drain")?
            {
                return Ok(if stopped {
                    ObserverDrainOutcome::StoppedWhileDraining(Some(status))
                } else {
                    ObserverDrainOutcome::Exited(status)
                });
            }
            if started.elapsed() >= timeout {
                return Ok(if stopped {
                    ObserverDrainOutcome::StoppedWhileDraining(None)
                } else {
                    ObserverDrainOutcome::TimedOut
                });
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            std::thread::sleep(remaining.min(poll_interval));
        }
    }

    fn stop_on_bridge_shutdown(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        #[cfg(test)]
        if let Some(message) = self.inject_stop_error.take() {
            return Err(io::Error::other(message));
        }
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        self.send_sigterm();
        if let Some(status) = launch::wait_for_child_exit_bounded(&mut self.child, timeout)? {
            self.status = Some(status);
            return Ok(status);
        }
        let kill_error = self.child.kill().err();
        match launch::wait_for_child_exit_bounded(&mut self.child, PREP_CHILD_TERMINATE_TIMEOUT) {
            Ok(Some(status)) => {
                self.status = Some(status);
                Ok(status)
            }
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                match kill_error {
                    Some(error) => format!(
                        "observer child {} remained alive after SIGTERM timeout and SIGKILL failed ({error})",
                        self.child.id()
                    ),
                    None => format!(
                        "observer child {} remained alive after SIGTERM timeout and SIGKILL reap timeout",
                        self.child.id()
                    ),
                },
            )),
            Err(wait_error) => Err(io::Error::new(
                wait_error.kind(),
                match kill_error {
                    Some(error) => format!(
                        "failed to reap observer child {} after SIGKILL failed ({error}): {wait_error}",
                        self.child.id()
                    ),
                    None => format!(
                        "failed to reap observer child {} after SIGKILL: {wait_error}",
                        self.child.id()
                    ),
                },
            )),
        }
    }
}

#[cfg(unix)]
impl Drop for OwnedObserverChild {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.stop_on_bridge_shutdown(OBSERVER_DROP_DRAIN_TIMEOUT);
        }
    }
}

#[cfg(windows)]
fn format_windows_teardown_failure(
    headline: &str,
    job_error: Option<&io::Error>,
    kill_error: Option<&io::Error>,
) -> String {
    let mut details = Vec::new();
    if let Some(error) = job_error {
        details.push(format!("job teardown failed: {error}"));
    }
    if let Some(error) = kill_error {
        details.push(format!("child termination failed: {error}"));
    }
    if details.is_empty() {
        headline.to_string()
    } else {
        format!("{headline} ({})", details.join("; "))
    }
}

#[cfg(windows)]
struct OwnedObserverChild {
    job: Option<launch::windows_job::WindowsJob>,
    child: Child,
    status: Option<ExitStatus>,
    shutdown_control: DesktopShutdownControl,
    #[cfg(test)]
    inject_stop_error: Option<String>,
}

#[cfg(windows)]
impl OwnedObserverChild {
    fn spawn_with_shutdown_control(
        plan: &LaunchPlan,
        mut shutdown_control: DesktopShutdownControl,
        executable: &Path,
        genesis: &Path,
        release_tag: Option<&str>,
    ) -> Result<Self> {
        shutdown_control.arm_receipt_for_release(executable, genesis, release_tag)?;
        let armed_plan = plan
            .clone()
            .with_desktop_shutdown_token_file(shutdown_control.token_file())
            .with_desktop_lifecycle_nonce(shutdown_control.lifecycle_nonce_hex());
        let mut command = launch::command_for(&armed_plan);
        command.stdin(Stdio::null());
        match launch::windows_job::spawn_in_kill_on_close_job(&mut command) {
            Ok((job, child)) => Ok(Self {
                job: Some(job),
                child,
                status: None,
                shutdown_control,
                #[cfg(test)]
                inject_stop_error: None,
            }),
            Err(spawn_error) => {
                let cancel_result = shutdown_control.cancel_before_spawn();
                let base = anyhow::Error::new(spawn_error);
                match cancel_result {
                    Ok(()) => Err(base.context(format!(
                        "could not start {}",
                        armed_plan.program.display()
                    ))),
                    Err(cancel_error) => Err(base.context(format!(
                        "could not start {} (and failed to cancel freshly armed shutdown receipt: {cancel_error:#})",
                        armed_plan.program.display()
                    ))),
                }
            }
        }
    }

    #[cfg(test)]
    fn id(&self) -> u32 {
        self.child.id()
    }

    #[cfg(test)]
    fn set_inject_stop_error(&mut self, message: impl Into<String>) {
        self.inject_stop_error = Some(message.into());
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        if let Some(status) = self.child.try_wait()? {
            self.status = Some(status);
            self.job.take();
            return Ok(Some(status));
        }
        Ok(None)
    }

    fn drain_gracefully_for_promotion(
        &mut self,
        timeout: Duration,
        poll_interval: Duration,
        stop_requested: &impl Fn() -> Option<i32>,
    ) -> Result<ObserverDrainOutcome> {
        if let Some(status) = self
            .try_wait()
            .context("failed to inspect Windows observer before authenticated shutdown")?
        {
            return Ok(ObserverDrainOutcome::Exited(status));
        }
        let target_pid = self.child.id();
        self.shutdown_control
            .publish_shutdown_request(target_pid)
            .context("failed to publish authenticated Windows observer shutdown request")?;
        let started = Instant::now();
        let mut stopped = false;
        loop {
            if stop_requested().is_some() {
                stopped = true;
            }
            if let Some(status) = self
                .try_wait()
                .context("failed to inspect Windows observer during authenticated shutdown drain")?
            {
                return Ok(if stopped {
                    ObserverDrainOutcome::StoppedWhileDraining(Some(status))
                } else {
                    ObserverDrainOutcome::Exited(status)
                });
            }
            if started.elapsed() >= timeout {
                let removed = self
                    .shutdown_control
                    .cancel_unconsumed_shutdown_request(target_pid)
                    .context(
                        "failed to clean up unconsumed Windows observer shutdown request after promotion drain timeout",
                    )?;
                if !removed
                    && let Some(status) = self.try_wait().context(
                        "failed to inspect Windows observer after shutdown request was consumed at promotion drain timeout",
                    )?
                {
                    return Ok(if stopped || stop_requested().is_some() {
                        ObserverDrainOutcome::StoppedWhileDraining(Some(status))
                    } else {
                        ObserverDrainOutcome::Exited(status)
                    });
                }
                return Ok(if stopped {
                    ObserverDrainOutcome::StoppedWhileDraining(None)
                } else {
                    ObserverDrainOutcome::TimedOut
                });
            }
            let remaining = timeout.saturating_sub(started.elapsed());
            std::thread::sleep(remaining.min(poll_interval));
        }
    }

    fn verify_and_consume_clean_ack(&mut self) -> Result<()> {
        self.shutdown_control.verify_and_consume_clean_ack()
    }

    fn stop_on_bridge_shutdown(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        #[cfg(test)]
        if let Some(message) = self.inject_stop_error.take() {
            return Err(io::Error::other(message));
        }
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        let job_error = self
            .job
            .take()
            .and_then(|job| job.terminate_and_close().err());
        let kill_error = self
            .child
            .kill()
            .err()
            .filter(|error| error.kind() != io::ErrorKind::InvalidInput);
        match launch::wait_for_child_exit_bounded(&mut self.child, timeout) {
            Ok(Some(status)) => {
                self.status = Some(status);
                if let Some(error) = job_error {
                    return Err(io::Error::new(
                        error.kind(),
                        format!(
                            "Windows observer child exited ({status}) but job teardown failed: {error}"
                        ),
                    ));
                }
                Ok(status)
            }
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format_windows_teardown_failure(
                    "timed out waiting for Windows observer child to exit during bridge stop",
                    job_error.as_ref(),
                    kill_error.as_ref(),
                ),
            )),
            Err(wait_error) => Err(io::Error::new(
                wait_error.kind(),
                format_windows_teardown_failure(
                    &format!("failed waiting for Windows observer child to exit: {wait_error}"),
                    job_error.as_ref(),
                    kill_error.as_ref(),
                ),
            )),
        }
    }
}

#[cfg(windows)]
impl Drop for OwnedObserverChild {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.stop_on_bridge_shutdown(PREP_CHILD_TERMINATE_TIMEOUT);
        }
    }
}

#[cfg(unix)]
struct OwnedPrepChild {
    child: Child,
    stdin_keepalive: Option<ChildStdin>,
    status: Option<ExitStatus>,
    #[cfg(test)]
    inject_cancel_error: Option<String>,
}

#[cfg(unix)]
impl OwnedPrepChild {
    fn spawn_command(
        command: &mut std::process::Command,
    ) -> std::result::Result<Self, PrepSpawnError> {
        use std::os::unix::process::CommandExt;

        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .process_group(0);
        #[cfg(target_os = "linux")]
        {
            let parent_pid = unsafe { libc::getpid() };
            unsafe {
                command.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != parent_pid {
                        libc::_exit(1);
                    }
                    Ok(())
                });
            }
        }
        let mut child = command.spawn().map_err(PrepSpawnError::Retryable)?;
        let stdin_keepalive = child.stdin.take();
        Ok(Self {
            child,
            stdin_keepalive,
            status: None,
            #[cfg(test)]
            inject_cancel_error: None,
        })
    }

    fn spawn_for_layout(
        layout: &Layout,
        candidates: &[PathBuf],
    ) -> std::result::Result<Self, PrepSpawnError> {
        let mut command = release::quiet_command(&layout.launcher);
        command
            .arg(PREPARE_MODEL_SUBCOMMAND)
            .arg("--node-dir")
            .arg(&layout.node_dir)
            .arg("--legacy-data-dir")
            .arg(&layout.legacy_data_dir)
            .arg("--watch-stdin-eof");
        for candidate in candidates {
            command.arg("--candidate").arg(candidate);
        }
        Self::spawn_command(&mut command)
    }

    #[cfg(test)]
    fn set_inject_cancel_error(&mut self, message: impl Into<String>) {
        self.inject_cancel_error = Some(message.into());
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        if let Some(status) = self.child.try_wait()? {
            self.status = Some(status);
            self.stdin_keepalive = None;
            return Ok(Some(status));
        }
        Ok(None)
    }

    fn cancel_and_join(&mut self, timeout: Duration) -> io::Result<()> {
        #[cfg(test)]
        if let Some(message) = self.inject_cancel_error.take() {
            return Err(io::Error::other(message));
        }
        self.stdin_keepalive = None;
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        if let Some(pgid) = libc::pid_t::try_from(self.child.id())
            .ok()
            .filter(|pgid| *pgid > 0)
        {
            unsafe {
                libc::kill(-pgid, libc::SIGTERM);
            }
            if let Some(status) = launch::wait_for_child_exit_bounded(
                &mut self.child,
                timeout.min(PREP_CHILD_TERM_GRACE),
            )? {
                self.status = Some(status);
                return Ok(());
            }
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
        let _ = self.child.kill();
        match launch::wait_for_child_exit_bounded(&mut self.child, timeout)? {
            Some(status) => {
                self.status = Some(status);
                Ok(())
            }
            None => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for cancelled model preparation child to exit",
            )),
        }
    }
}

#[cfg(unix)]
impl Drop for OwnedPrepChild {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.cancel_and_join(PREP_CHILD_TERMINATE_TIMEOUT);
        }
    }
}

#[cfg(windows)]
struct OwnedPrepChild {
    job: Option<launch::windows_job::WindowsJob>,
    child: Child,
    stdin_keepalive: Option<ChildStdin>,
    status: Option<ExitStatus>,
    #[cfg(test)]
    inject_cancel_error: Option<String>,
}

#[cfg(windows)]
impl OwnedPrepChild {
    fn map_job_spawn_error(error: launch::windows_job::JobSpawnError) -> PrepSpawnError {
        match error {
            launch::windows_job::JobSpawnError::Spawn(io_error) => {
                PrepSpawnError::Retryable(io_error)
            }
            cleanup_error @ launch::windows_job::JobSpawnError::CleanupFailed { .. } => {
                PrepSpawnError::FatalCleanup(anyhow::Error::new(cleanup_error).context(
                    "fatal Windows job teardown failure while starting model preparation child",
                ))
            }
        }
    }

    fn spawn_command(
        command: &mut std::process::Command,
    ) -> std::result::Result<Self, PrepSpawnError> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        let (job, mut child) = launch::windows_job::spawn_in_kill_on_close_job(command)
            .map_err(Self::map_job_spawn_error)?;
        let stdin_keepalive = child.stdin.take();
        Ok(Self {
            job: Some(job),
            child,
            stdin_keepalive,
            status: None,
            #[cfg(test)]
            inject_cancel_error: None,
        })
    }

    fn spawn_for_layout(
        layout: &Layout,
        candidates: &[PathBuf],
    ) -> std::result::Result<Self, PrepSpawnError> {
        let mut command = release::quiet_command(&layout.launcher);
        command
            .arg(PREPARE_MODEL_SUBCOMMAND)
            .arg("--node-dir")
            .arg(&layout.node_dir)
            .arg("--legacy-data-dir")
            .arg(&layout.legacy_data_dir)
            .arg("--watch-stdin-eof");
        for candidate in candidates {
            command.arg("--candidate").arg(candidate);
        }
        Self::spawn_command(&mut command)
    }

    #[cfg(test)]
    fn id(&self) -> u32 {
        self.child.id()
    }

    #[cfg(test)]
    fn set_inject_cancel_error(&mut self, message: impl Into<String>) {
        self.inject_cancel_error = Some(message.into());
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        if let Some(status) = self.child.try_wait()? {
            self.status = Some(status);
            self.stdin_keepalive = None;
            if let Some(job) = self.job.take() {
                let _ = job.terminate_and_close();
            }
            return Ok(Some(status));
        }
        Ok(None)
    }

    fn cancel_and_join(&mut self, timeout: Duration) -> io::Result<()> {
        #[cfg(test)]
        if let Some(message) = self.inject_cancel_error.take() {
            return Err(io::Error::other(message));
        }
        self.stdin_keepalive = None;
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        let job_error = self
            .job
            .take()
            .and_then(|job| job.terminate_and_close().err());
        let kill_error = self
            .child
            .kill()
            .err()
            .filter(|error| error.kind() != io::ErrorKind::InvalidInput);
        match launch::wait_for_child_exit_bounded(&mut self.child, timeout) {
            Ok(Some(status)) => {
                self.status = Some(status);
                if let Some(error) = job_error {
                    return Err(io::Error::new(
                        error.kind(),
                        format!(
                            "Windows model preparation child exited ({status}) but job teardown failed: {error}"
                        ),
                    ));
                }
                Ok(())
            }
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format_windows_teardown_failure(
                    "timed out waiting for cancelled Windows model preparation child to exit",
                    job_error.as_ref(),
                    kill_error.as_ref(),
                ),
            )),
            Err(wait_error) => Err(io::Error::new(
                wait_error.kind(),
                format_windows_teardown_failure(
                    &format!(
                        "failed waiting for cancelled Windows model preparation child: {wait_error}"
                    ),
                    job_error.as_ref(),
                    kill_error.as_ref(),
                ),
            )),
        }
    }
}

#[cfg(windows)]
impl Drop for OwnedPrepChild {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.cancel_and_join(PREP_CHILD_TERMINATE_TIMEOUT);
        }
    }
}

#[cfg(unix)]
struct OwnedDesktopHelperChild {
    child: Child,
    stdin_keepalive: Option<ChildStdin>,
    status: Option<ExitStatus>,
}

#[cfg(unix)]
impl OwnedDesktopHelperChild {
    fn spawn_command(command: &mut std::process::Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let mut child = command.spawn()?;
        let stdin_keepalive = child.stdin.take();
        Ok(Self {
            child,
            stdin_keepalive,
            status: None,
        })
    }

    fn spawn_for_context(ctx: &ActivationContext<'_>) -> io::Result<Self> {
        let mut command = release::quiet_command(&ctx.layout.launcher);
        command
            .arg(DESKTOP_SUPERVISOR_SUBCOMMAND)
            .arg("--node-dir")
            .arg(&ctx.layout.node_dir)
            .arg("--legacy-data-dir")
            .arg(&ctx.layout.legacy_data_dir)
            .arg("--rpc")
            .arg(ctx.invocation.rpc.to_string())
            .arg("--p2p-port")
            .arg(ctx.invocation.p2p_port.to_string());
        if let Some(model) = &ctx.invocation.model {
            command.arg("--legacy-model").arg(model);
        }
        Self::spawn_command(&mut command)
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        if let Some(status) = self.child.try_wait()? {
            self.status = Some(status);
            self.stdin_keepalive = None;
            return Ok(Some(status));
        }
        Ok(None)
    }

    fn send_sigterm(&self) {
        if self.status.is_some() {
            return;
        }
        if let Some(pid) = libc::pid_t::try_from(self.child.id())
            .ok()
            .filter(|pid| *pid > 0)
        {
            unsafe {
                libc::kill(pid, libc::SIGTERM);
            }
        }
    }

    fn stop_and_join(&mut self, timeout: Duration) -> io::Result<ExitStatus> {
        self.stdin_keepalive = None;
        if let Some(status) = self.try_wait()? {
            return Ok(status);
        }
        self.send_sigterm();
        if let Some(status) = launch::wait_for_child_exit_bounded(&mut self.child, timeout)? {
            self.status = Some(status);
            return Ok(status);
        }
        let kill_error = self.child.kill().err();
        match launch::wait_for_child_exit_bounded(&mut self.child, PREP_CHILD_TERMINATE_TIMEOUT) {
            Ok(Some(status)) => {
                self.status = Some(status);
                Ok(status)
            }
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                match kill_error {
                    Some(error) => format!(
                        "desktop supervisor helper {} remained alive after SIGTERM timeout and SIGKILL failed ({error})",
                        self.child.id()
                    ),
                    None => format!(
                        "desktop supervisor helper {} remained alive after stop timeout",
                        self.child.id()
                    ),
                },
            )),
            Err(wait_error) => Err(io::Error::new(
                wait_error.kind(),
                format!(
                    "failed to reap desktop supervisor helper {}: {wait_error}",
                    self.child.id()
                ),
            )),
        }
    }

    fn wait_forwarding_stop(
        &mut self,
        poll_interval: Duration,
        stop_timeout: Duration,
        stop_requested: &impl Fn() -> Option<i32>,
    ) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            if stop_requested().is_some() {
                return self.stop_and_join(stop_timeout);
            }
            std::thread::sleep(poll_interval);
        }
    }
}

#[cfg(unix)]
impl Drop for OwnedDesktopHelperChild {
    fn drop(&mut self) {
        if self.status.is_none() {
            let _ = self.stop_and_join(OBSERVER_DROP_DRAIN_TIMEOUT);
        }
    }
}

fn write_state(
    ctx: &ActivationContext<'_>,
    plan: &LaunchPlan,
    compute_description: String,
    log: &mut Log,
    announce_banner: bool,
) -> Result<()> {
    let record = BridgeState {
        schema: STATE_SCHEMA.to_string(),
        bridge_version: env!("CARGO_PKG_VERSION").to_string(),
        legacy_kind: ctx.invocation.kind.label().to_string(),
        legacy_data_dir: ctx.layout.legacy_data_dir.to_string_lossy().into_owned(),
        legacy_rpc_port: ctx.invocation.rpc.port(),
        legacy_p2p_port: ctx.invocation.p2p_port,
        legacy_model: ctx
            .invocation
            .model
            .as_ref()
            .map(|model| model.to_string_lossy().into_owned()),
        archive_record: ctx.archived.path.to_string_lossy().into_owned(),
        archive_generation: ctx.archived.generation,
        node_release_tag: ctx.pins.node_release.tag.clone(),
        node_binary: ctx.release.node.to_string_lossy().into_owned(),
        node_data_dir: ctx.layout.data_dir().to_string_lossy().into_owned(),
        node_keyfile: ctx.layout.keyfile().to_string_lossy().into_owned(),
        node_address: ctx.address.to_string(),
        node_rpc: format!("127.0.0.1:{}", ctx.invocation.rpc.port()),
        stake: 0,
        community_registration: plan.community,
        compute: compute_description,
        supervisor: state::detect_supervisor(ctx.invocation.kind == LegacyKind::Desktop),
        updated_unix: unix_now(),
    };
    record.write(&ctx.layout.state_file())?;
    if announce_banner {
        let compute = match &plan.compute_model {
            Some(model) => Compute::On(model.clone()),
            None => Compute::Off(record.compute.clone()),
        };
        let next = consent::next_step(ctx.layout, ctx.invocation, ctx.pins, &compute);
        crate::run::announce(log, &record, ctx.pins, &next);
    }
    Ok(())
}

fn resolve_post_prep_with(
    ctx: &ActivationContext<'_>,
    log: &mut Log,
    resolve_role: impl FnOnce(&Layout, &Pins, &Path, &Compute, &mut Log) -> Result<WorkerLaunchRole>,
) -> Result<PostPrepResolution> {
    if !ctx.pins.node_release.worker_names_privacy_safe {
        return Ok(PostPrepResolution::StayObserver(format!(
            "arc-node {} would publish this computer's hostname when it registers, so community registration and compute stay off until a bridge release pins a privacy-safe build",
            ctx.pins.node_release.version
        )));
    }
    if consent::enrollment(ctx.layout)? == ComputeEnrollment::ExplicitOptOut {
        return Ok(PostPrepResolution::OptedOut);
    }
    let compute = consent::decide(ctx.layout, ctx.invocation, ctx.pins)?;
    if !compute.is_on() {
        return Ok(PostPrepResolution::RetryableFailure(
            "model preparation finished without producing a verified model record".to_string(),
        ));
    }
    match resolve_role(ctx.layout, ctx.pins, &ctx.release.node, &compute, log)? {
        WorkerLaunchRole::Observer(reason) => Ok(PostPrepResolution::StayObserver(reason)),
        role => {
            let plan =
                launch::plan_for_role(ctx.layout, ctx.invocation, ctx.pins, ctx.release, &role);
            launch::check_autodiscovery(&plan)?;
            Ok(PostPrepResolution::Ready { plan, role })
        }
    }
}

fn resolve_post_prep(ctx: &ActivationContext<'_>, log: &mut Log) -> Result<PostPrepResolution> {
    resolve_post_prep_with(ctx, log, shard_policy::resolve_worker_role)
}

fn check_prep_admission_with(
    ctx: &ActivationContext<'_>,
    log: &mut Log,
    memory_probe: impl FnOnce() -> std::result::Result<u64, MemoryProbeError>,
) -> Result<PrepAdmission> {
    if !ctx.pins.node_release.worker_names_privacy_safe {
        return Ok(PrepAdmission::StayObserver(format!(
            "arc-node {} would publish this computer's hostname when it registers, so community registration and compute stay off until a bridge release pins a privacy-safe build",
            ctx.pins.node_release.version
        )));
    }
    let enrollment = match consent::enrollment(ctx.layout) {
        Ok(ComputeEnrollment::ExplicitOptOut) => return Ok(PrepAdmission::OptedOut),
        Ok(enrollment) => enrollment,
        Err(error) => {
            log.warn(&format!(
                "could not read compute consent before preparation: {error:#}"
            ));
            return Ok(PrepAdmission::ConfigError(format!(
                "invalid compute consent ({error:#}); continuing as observer"
            )));
        }
    };
    let worker_mode = match consent::read_worker_mode(ctx.layout) {
        Ok(mode) => mode,
        Err(error) => {
            log.warn(&format!(
                "could not read compute worker mode before preparation: {error:#}"
            ));
            return Ok(PrepAdmission::ConfigError(format!(
                "invalid compute worker mode ({error:#}); continuing as observer"
            )));
        }
    };
    match preflight_auto_activation_gate(
        enrollment,
        worker_mode,
        ctx.pins.shard_worker.is_some(),
        memory_probe,
        log,
    )? {
        Some(reason) => Ok(PrepAdmission::StayObserver(reason)),
        None => Ok(PrepAdmission::Allow),
    }
}

fn check_prep_admission(ctx: &ActivationContext<'_>, log: &mut Log) -> Result<PrepAdmission> {
    check_prep_admission_with(ctx, log, shard_policy::preflight_host_memory)
}

#[derive(Clone, Copy)]
struct SuperviseTiming<'a> {
    retry_backoffs: &'a [Duration],
    retry_cooldown: Duration,
    poll_interval: Duration,
    drain_timeout: Duration,
    stop_drain_timeout: Duration,
}

impl SuperviseTiming<'static> {
    fn production(stop_drain_timeout: Duration) -> Self {
        Self {
            retry_backoffs: &PREP_RETRY_BACKOFFS,
            retry_cooldown: PREP_RETRY_COOLDOWN,
            poll_interval: SUPERVISOR_POLL_INTERVAL,
            drain_timeout: OBSERVER_GRACEFUL_DRAIN_TIMEOUT,
            stop_drain_timeout,
        }
    }
}

fn is_retryable_prep_exit_code(code: Option<i32>) -> bool {
    matches!(code, Some(exit::EX_TEMPFAIL | exit::EX_UNAVAILABLE))
}

fn is_retryable_prep_exit(status: ExitStatus) -> bool {
    is_retryable_prep_exit_code(status.code())
}

fn exit_code_for_status(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    1
}

fn finalize_stop_cleanup(
    prep_cleanup: io::Result<Option<()>>,
    observer_cleanup: io::Result<ExitStatus>,
    signal: i32,
) -> Result<SupervisorOutcome> {
    match (prep_cleanup, observer_cleanup) {
        (Ok(_), Ok(status)) => {
            let code = status.code().unwrap_or(128 + signal);
            Ok(SupervisorOutcome::Exit(code))
        }
        (Err(prep_error), Ok(_)) => Err(anyhow!(
            "bridge stop failed to clean up model preparation child: {prep_error}"
        )),
        (Ok(_), Err(observer_error)) => Err(anyhow!(
            "bridge stop failed to clean up observer child: {observer_error}"
        )),
        (Err(prep_error), Err(observer_error)) => Err(anyhow!(
            "bridge stop failed to clean up model preparation child ({prep_error}) and observer child ({observer_error})"
        )),
    }
}

fn cleanup_observer_if_live(
    observer: &mut OwnedObserverChild,
    timeout: Duration,
) -> io::Result<()> {
    match observer.try_wait() {
        Ok(Some(_)) => Ok(()),
        Ok(None) => observer.stop_on_bridge_shutdown(timeout).map(|_| ()),
        Err(wait_error) => match observer.stop_on_bridge_shutdown(timeout) {
            Ok(_) => Err(wait_error),
            Err(stop_error) => Err(io::Error::new(
                stop_error.kind(),
                format!("observer inspection failed ({wait_error}) and stop failed ({stop_error})"),
            )),
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn supervise_loop_with_admission(
    ctx: &ActivationContext<'_>,
    observer_plan: &LaunchPlan,
    observer: &mut OwnedObserverChild,
    timing: SuperviseTiming<'_>,
    log: &mut Log,
    stop_requested: impl Fn() -> Option<i32>,
    mut check_admission: impl FnMut(&mut Log) -> Result<PrepAdmission>,
    mut spawn_prep: impl FnMut(u32) -> std::result::Result<OwnedPrepChild, PrepSpawnError>,
    mut on_prep_succeeded: impl FnMut(&mut Log) -> Result<PostPrepResolution>,
) -> Result<SupervisorOutcome> {
    let mut prep_child: Option<OwnedPrepChild> = None;
    let result = supervise_loop_inner(
        ctx,
        observer_plan,
        observer,
        &mut prep_child,
        timing,
        log,
        &stop_requested,
        &mut check_admission,
        &mut spawn_prep,
        &mut on_prep_succeeded,
    );
    match result {
        Ok(outcome) => {
            if let Some(mut prep) = prep_child.take()
                && let Err(prep_error) = prep.cancel_and_join(PREP_CHILD_TERMINATE_TIMEOUT)
            {
                let mut detail = format!(
                    "model preparation child failed to exit cleanly during supervisor completion: {prep_error}"
                );
                if let Err(observer_error) =
                    cleanup_observer_if_live(observer, timing.stop_drain_timeout)
                {
                    detail.push_str(&format!("; observer cleanup failed: {observer_error}"));
                }
                return Err(anyhow!(detail));
            }
            Ok(outcome)
        }
        Err(primary_error) => {
            let mut cleanup_errors: Vec<String> = Vec::new();
            if let Some(mut prep) = prep_child.take()
                && let Err(error) = prep.cancel_and_join(PREP_CHILD_TERMINATE_TIMEOUT)
            {
                cleanup_errors.push(format!("model preparation cleanup failed: {error}"));
            }
            if let Err(error) = cleanup_observer_if_live(observer, timing.stop_drain_timeout) {
                cleanup_errors.push(format!("observer cleanup failed: {error}"));
            }
            if cleanup_errors.is_empty() {
                Err(primary_error)
            } else {
                Err(primary_error.context(format!(
                    "supervisor cleanup also failed ({})",
                    cleanup_errors.join("; ")
                )))
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn supervise_loop(
    ctx: &ActivationContext<'_>,
    observer_plan: &LaunchPlan,
    observer: &mut OwnedObserverChild,
    timing: SuperviseTiming<'_>,
    log: &mut Log,
    stop_requested: impl Fn() -> Option<i32>,
    spawn_prep: impl FnMut(u32) -> std::result::Result<OwnedPrepChild, PrepSpawnError>,
    on_prep_succeeded: impl FnMut(&mut Log) -> Result<PostPrepResolution>,
) -> Result<SupervisorOutcome> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let timed_out = std::cell::Cell::new(false);
    let outcome = supervise_loop_with_admission(
        ctx,
        observer_plan,
        observer,
        timing,
        log,
        || {
            if Instant::now() >= deadline {
                timed_out.set(true);
                Some(0)
            } else {
                stop_requested()
            }
        },
        |log| check_prep_admission_with(ctx, log, || Ok(8 * shard_policy::GIB)),
        spawn_prep,
        on_prep_succeeded,
    );
    assert!(
        !timed_out.get(),
        "supervisor exceeded the 60-second test deadline; fix retry progress or the observer exit condition: {outcome:?}"
    );
    outcome
}

#[allow(clippy::too_many_arguments)]
fn supervise_loop_inner(
    ctx: &ActivationContext<'_>,
    observer_plan: &LaunchPlan,
    observer: &mut OwnedObserverChild,
    prep_child: &mut Option<OwnedPrepChild>,
    timing: SuperviseTiming<'_>,
    log: &mut Log,
    stop_requested: &impl Fn() -> Option<i32>,
    check_admission: &mut impl FnMut(&mut Log) -> Result<PrepAdmission>,
    spawn_prep: &mut impl FnMut(u32) -> std::result::Result<OwnedPrepChild, PrepSpawnError>,
    on_prep_succeeded: &mut impl FnMut(&mut Log) -> Result<PostPrepResolution>,
) -> Result<SupervisorOutcome> {
    let mut retry = PrepRetryState::initial();

    loop {
        if let Some(signal) = stop_requested() {
            let prep_cleanup = prep_child
                .take()
                .map(|mut prep| prep.cancel_and_join(PREP_CHILD_TERMINATE_TIMEOUT))
                .transpose();
            let observer_cleanup = observer.stop_on_bridge_shutdown(timing.stop_drain_timeout);
            return finalize_stop_cleanup(prep_cleanup, observer_cleanup, signal);
        }

        if let Some(status) = observer
            .try_wait()
            .context("failed to inspect observer process state")?
        {
            if let Some(mut prep) = prep_child.take() {
                prep.cancel_and_join(PREP_CHILD_TERMINATE_TIMEOUT)
                    .with_context(|| {
                        format!(
                            "observer exited ({status}) but cancelling model preparation child failed"
                        )
                    })?;
            }
            return Ok(SupervisorOutcome::Exit(exit_code_for_status(status)));
        }

        if prep_child.is_none()
            && let Some(retry_at) = retry.next_retry_at
            && Instant::now() >= retry_at
        {
            retry.next_retry_at = None;
            match check_admission(log)? {
                PrepAdmission::OptedOut => {
                    let _ = write_state(
                        ctx,
                        observer_plan,
                        "off: the operator turned compute contribution off".to_string(),
                        log,
                        false,
                    );
                }
                PrepAdmission::ConfigError(reason) => {
                    let _ = write_state(ctx, observer_plan, format!("off: {reason}"), log, false);
                }
                PrepAdmission::StayObserver(reason) => {
                    write_state(ctx, observer_plan, format!("off: {reason}"), log, false)?;
                }
                PrepAdmission::Allow => {
                    if let Some(signal) = stop_requested() {
                        let observer_cleanup =
                            observer.stop_on_bridge_shutdown(timing.stop_drain_timeout);
                        return finalize_stop_cleanup(Ok(None), observer_cleanup, signal);
                    }
                    if let Some(status) = observer
                        .try_wait()
                        .context("failed to inspect observer process state")?
                    {
                        return Ok(SupervisorOutcome::Exit(exit_code_for_status(status)));
                    }
                    match spawn_prep(retry.total_attempt) {
                        Ok(child) => {
                            *prep_child = Some(child);
                        }
                        Err(PrepSpawnError::FatalCleanup(error)) => {
                            return Err(error);
                        }
                        Err(PrepSpawnError::Retryable(error)) => {
                            log.warn(&format!(
                                "could not start model preparation attempt {}/{MAX_PREP_ATTEMPTS}: {error}",
                                retry.burst_attempt
                            ));
                            schedule_retry_or_stay_observer(
                                ctx,
                                observer_plan,
                                &mut retry,
                                timing,
                                PrepRetryPolicy::BurstOnly,
                                &format!("could not start model preparation: {error}"),
                                log,
                            )?;
                        }
                    }
                }
            }
        }

        let prep_finished = match prep_child.as_mut() {
            Some(child) => child
                .try_wait()
                .context("failed to inspect model preparation child state")?,
            None => None,
        };
        if let Some(status) = prep_finished {
            let _ = prep_child.take();
            if !status.success() {
                let reason = format!(
                    "model preparation exited with {}",
                    exit_code_for_status(status)
                );
                if is_retryable_prep_exit(status) {
                    log.warn(&format!(
                        "automatic model preparation attempt {}/{MAX_PREP_ATTEMPTS} failed transiently: {reason}",
                        retry.burst_attempt
                    ));
                    schedule_retry_or_stay_observer(
                        ctx,
                        observer_plan,
                        &mut retry,
                        timing,
                        PrepRetryPolicy::BurstThenCooldown,
                        &reason,
                        log,
                    )?;
                } else {
                    log.warn(&format!(
                        "automatic model preparation stopped after non-retryable failure: {reason}"
                    ));
                    record_non_retryable_prep_stop(ctx, observer_plan, &mut retry, &reason, log)?;
                }
            } else {
                match on_prep_succeeded(log)? {
                    PostPrepResolution::OptedOut => {
                        retry.next_retry_at = None;
                        write_state(
                            ctx,
                            observer_plan,
                            "off: the operator turned compute contribution off".to_string(),
                            log,
                            false,
                        )?;
                    }
                    PostPrepResolution::StayObserver(reason) => {
                        retry.next_retry_at = None;
                        write_state(ctx, observer_plan, format!("off: {reason}"), log, false)?;
                    }
                    PostPrepResolution::RetryableFailure(reason) => {
                        log.warn(&format!(
                            "automatic model preparation attempt {}/{MAX_PREP_ATTEMPTS} incomplete: {reason}",
                            retry.burst_attempt
                        ));
                        schedule_retry_or_stay_observer(
                            ctx,
                            observer_plan,
                            &mut retry,
                            timing,
                            PrepRetryPolicy::BurstOnly,
                            &reason,
                            log,
                        )?;
                    }
                    PostPrepResolution::Ready { plan, role } => {
                        log.info(
                            "pinned model verified and worker qualified; gracefully draining observer before worker promotion",
                        );
                        match observer.drain_gracefully_for_promotion(
                            timing.drain_timeout,
                            timing.poll_interval,
                            stop_requested,
                        )? {
                            ObserverDrainOutcome::Exited(status) => {
                                if !status.success() {
                                    let code = exit_code_for_status(status);
                                    log.warn(&format!(
                                        "observer exited unsuccessfully ({status}, code {code}) during promotion drain; refusing worker promotion"
                                    ));
                                    let _ = write_state(
                                        ctx,
                                        observer_plan,
                                        format!(
                                            "off: observer exited unsuccessfully ({status}) during promotion drain; refusing worker promotion"
                                        ),
                                        log,
                                        false,
                                    );
                                    return Err(anyhow!(
                                        "observer exited unsuccessfully ({status}) during promotion drain; refusing worker promotion"
                                    ));
                                }
                                #[cfg(windows)]
                                {
                                    if let Err(err) = observer.verify_and_consume_clean_ack() {
                                        log.warn(&format!(
                                            "refusing Windows worker promotion because authenticated clean shutdown ACK verification failed ({err:#}); pending shutdown receipt preserved"
                                        ));
                                        let _ = write_state(
                                            ctx,
                                            observer_plan,
                                            format!(
                                                "off: observer exited without a verified clean shutdown ACK ({err:#}); pending shutdown receipt preserved"
                                            ),
                                            log,
                                            false,
                                        );
                                        return Err(err.context(
                                            "refusing Windows worker promotion without verified authenticated clean shutdown ACK",
                                        ));
                                    }
                                }
                                if stop_requested().is_some() {
                                    return Ok(SupervisorOutcome::Exit(EX_OK));
                                }
                                if consent::enrollment(ctx.layout)?
                                    == ComputeEnrollment::ExplicitOptOut
                                {
                                    return Ok(SupervisorOutcome::Promote {
                                        plan: Box::new(observer_plan.clone()),
                                        role: WorkerLaunchRole::Observer(
                                            "the operator turned compute contribution off"
                                                .to_string(),
                                        ),
                                    });
                                }
                                return Ok(SupervisorOutcome::Promote {
                                    plan: Box::new(plan),
                                    role,
                                });
                            }
                            ObserverDrainOutcome::StoppedWhileDraining(Some(status)) => {
                                return Ok(SupervisorOutcome::Exit(exit_code_for_status(status)));
                            }
                            ObserverDrainOutcome::StoppedWhileDraining(None) => {
                                #[cfg(unix)]
                                let remaining_stop_timeout = Duration::ZERO;
                                #[cfg(not(unix))]
                                let remaining_stop_timeout = timing.stop_drain_timeout;
                                let status = observer
                                    .stop_on_bridge_shutdown(remaining_stop_timeout)
                                    .context(
                                        "observer failed to stop cleanly after bridge stop arrived during promotion drain",
                                    )?;
                                let fallback = stop_requested().map_or(1, |signal| 128 + signal);
                                return Ok(SupervisorOutcome::Exit(
                                    status.code().unwrap_or(fallback),
                                ));
                            }
                            ObserverDrainOutcome::TimedOut => {
                                log.warn(
                                    "observer did not drain cleanly within its promotion timeout; keeping observer running without force-killing",
                                );
                                write_state(
                                    ctx,
                                    observer_plan,
                                    "off: pinned model verified, but observer did not drain cleanly for promotion; restart the node to activate partial-shard compute"
                                        .to_string(),
                                    log,
                                    false,
                                )?;
                            }
                        }
                    }
                }
            }
        }

        std::thread::sleep(timing.poll_interval);
    }
}

#[cfg(unix)]
fn supervise_promoted_worker(
    worker: &mut OwnedObserverChild,
    stop_drain_timeout: Duration,
    poll_interval: Duration,
    stop_requested: impl Fn() -> Option<i32>,
) -> Result<i32> {
    loop {
        if let Some(signal) = stop_requested() {
            let status = worker
                .stop_on_bridge_shutdown(stop_drain_timeout)
                .context("promoted worker failed to stop cleanly on bridge shutdown")?;
            return Ok(status.code().unwrap_or(128 + signal));
        }
        if let Some(status) = worker
            .try_wait()
            .context("failed to inspect promoted worker process state")?
        {
            return Ok(exit_code_for_status(status));
        }
        std::thread::sleep(poll_interval);
    }
}

fn record_non_retryable_prep_stop(
    ctx: &ActivationContext<'_>,
    observer_plan: &LaunchPlan,
    retry: &mut PrepRetryState,
    reason: &str,
    log: &mut Log,
) -> Result<()> {
    retry.next_retry_at = None;
    match consent::enrollment(ctx.layout) {
        Ok(ComputeEnrollment::ExplicitOptOut) => write_state(
            ctx,
            observer_plan,
            "off: the operator turned compute contribution off".to_string(),
            log,
            false,
        ),
        Ok(_) => write_state(
            ctx,
            observer_plan,
            format!(
                "off: automatic model preparation stopped after permanent failure ({reason}); continuing as observer"
            ),
            log,
            false,
        ),
        Err(error) => {
            log.warn(&format!(
                "could not read compute consent after preparation failure: {error:#}"
            ));
            write_state(
                ctx,
                observer_plan,
                format!("off: invalid compute consent ({error:#}); continuing as observer"),
                log,
                false,
            )
        }
    }
}

fn schedule_retry_or_stay_observer(
    ctx: &ActivationContext<'_>,
    observer_plan: &LaunchPlan,
    retry: &mut PrepRetryState,
    timing: SuperviseTiming<'_>,
    policy: PrepRetryPolicy,
    reason: &str,
    log: &mut Log,
) -> Result<()> {
    retry.next_retry_at = None;
    match consent::enrollment(ctx.layout) {
        Ok(ComputeEnrollment::ExplicitOptOut) => {
            return write_state(
                ctx,
                observer_plan,
                "off: the operator turned compute contribution off".to_string(),
                log,
                false,
            );
        }
        Ok(_) => {}
        Err(error) => {
            log.warn(&format!(
                "could not read compute consent after preparation failure: {error:#}"
            ));
            return write_state(
                ctx,
                observer_plan,
                format!("off: invalid compute consent ({error:#}); continuing as observer"),
                log,
                false,
            );
        }
    }
    if retry.burst_attempt < MAX_PREP_ATTEMPTS {
        let backoff = timing
            .retry_backoffs
            .get((retry.burst_attempt - 1) as usize)
            .or_else(|| timing.retry_backoffs.last())
            .copied()
            .unwrap_or(Duration::from_secs(15));
        retry.burst_attempt += 1;
        retry.total_attempt = retry.total_attempt.saturating_add(1);
        retry.next_retry_at = Some(Instant::now() + backoff);
        return Ok(());
    }
    match policy {
        PrepRetryPolicy::BurstThenCooldown => {
            retry.burst_attempt = 1;
            retry.total_attempt = retry.total_attempt.saturating_add(1);
            retry.next_retry_at = Some(Instant::now() + timing.retry_cooldown);
            log.warn(&format!(
                "automatic model preparation failed after {MAX_PREP_ATTEMPTS} attempts ({reason}); continuing as observer and retrying after {}s cooldown",
                timing.retry_cooldown.as_secs()
            ));
            write_state(
                ctx,
                observer_plan,
                format!(
                    "off: automatic model preparation failed after {MAX_PREP_ATTEMPTS} attempts ({reason}); continuing as observer and will retry after cooldown"
                ),
                log,
                false,
            )
        }
        PrepRetryPolicy::BurstOnly => write_state(
            ctx,
            observer_plan,
            format!(
                "off: automatic model preparation failed after {MAX_PREP_ATTEMPTS} attempts ({reason}); continuing as observer"
            ),
            log,
            false,
        ),
    }
}

fn launch_observer_directly(
    ctx: &ActivationContext<'_>,
    reason: String,
    lock: layout::BridgeLock,
    log: &mut Log,
) -> Result<i32> {
    let role = WorkerLaunchRole::Observer(reason);
    let plan = launch::plan_for_role(ctx.layout, ctx.invocation, ctx.pins, ctx.release, &role);
    launch::check_autodiscovery(&plan)?;
    #[cfg(windows)]
    {
        let platform = Platform::current()
            .ok_or_else(|| exit::refused("this platform has no v0.8 build to bridge to"))?;
        reconcile_windows_shutdown_receipt_if_present(
            ctx.layout,
            ctx.invocation,
            ctx.pins,
            ctx.release,
            platform,
            log,
        )?;
    }
    write_state(ctx, &plan, role.describe(), log, true)?;
    drop(lock);
    launch::exec(&plan)
}

fn preflight_auto_activation_gate(
    enrollment: ComputeEnrollment,
    worker_mode: WorkerModePreference,
    has_shard_pin: bool,
    memory_probe: impl FnOnce() -> std::result::Result<u64, MemoryProbeError>,
    log: &mut Log,
) -> Result<Option<String>> {
    if worker_mode == WorkerModePreference::Full {
        return Ok(None);
    }
    if !has_shard_pin {
        if worker_mode == WorkerModePreference::Shard {
            return Err(exit::refused(
                "explicit shard worker mode refused: the pinned release does not include a shard worker configuration",
            ));
        }
        if enrollment == ComputeEnrollment::DefaultEnrolled {
            return Ok(Some(
                "automatic partial-shard activation unavailable (the pinned release does not include a shard worker configuration)"
                    .to_string(),
            ));
        }
        return Ok(None);
    }
    match memory_probe() {
        Ok(_) => Ok(None),
        Err(MemoryProbeError::FatalCleanup(teardown)) => {
            Err(shard_policy::fatal_cleanup_launch_refusal(teardown))
        }
        Err(MemoryProbeError::Unavailable(reason)) => {
            if worker_mode == WorkerModePreference::Shard {
                return Err(exit::refused(format!(
                    "explicit shard worker mode refused: {reason}"
                )));
            }
            log.warn(&format!(
                "skipping automatic model preparation because host memory did not qualify: {reason}"
            ));
            Ok(Some(format!(
                "host memory did not qualify for partial-shard compute ({reason}); running as observer"
            )))
        }
    }
}

#[cfg(unix)]
fn finish_unix_promotion_without_supervision<G>(
    ctx: &ActivationContext<'_>,
    plan: &LaunchPlan,
    role: &WorkerLaunchRole,
    signal_guard: G,
    log: &mut Log,
    stop_requested: impl Fn() -> Option<i32>,
    exec_plan: impl FnOnce(&LaunchPlan) -> Result<i32>,
) -> Result<i32> {
    if stop_requested().is_some() {
        return Ok(EX_OK);
    }
    write_state(ctx, plan, role.describe(), log, false)?;
    drop(signal_guard);
    if stop_requested().is_some() {
        return Ok(EX_OK);
    }
    exec_plan(plan)
}

#[cfg(unix)]
fn supervise_in_process_unix(
    ctx: &ActivationContext<'_>,
    candidates: &[PathBuf],
    lock: layout::BridgeLock,
    signal_guard: SignalGuard,
    keep_supervising_promoted_worker: bool,
    log: &mut Log,
) -> Result<i32> {
    let observer_role = WorkerLaunchRole::Observer(
        "automatic compute activation is preparing the pinned model while serving as an observer"
            .to_string(),
    );
    let observer_plan = launch::plan_for_role(
        ctx.layout,
        ctx.invocation,
        ctx.pins,
        ctx.release,
        &observer_role,
    );
    launch::check_autodiscovery(&observer_plan)?;
    if stop_signal_received().is_some() {
        return Ok(EX_OK);
    }

    write_state(ctx, &observer_plan, observer_role.describe(), log, true)?;
    if stop_signal_received().is_some() {
        return Ok(EX_OK);
    }
    let mut observer = OwnedObserverChild::spawn(&observer_plan)
        .with_context(|| format!("could not start {}", observer_plan.program.display()))?;
    drop(lock);

    let outcome = supervise_loop_with_admission(
        ctx,
        &observer_plan,
        &mut observer,
        SuperviseTiming::production(OBSERVER_GRACEFUL_DRAIN_TIMEOUT),
        log,
        stop_signal_received,
        |log| check_prep_admission(ctx, log),
        |_| OwnedPrepChild::spawn_for_layout(ctx.layout, candidates),
        |log| resolve_post_prep(ctx, log),
    )?;

    match outcome {
        SupervisorOutcome::Exit(code) => Ok(code),
        SupervisorOutcome::Promote { plan, role } => {
            if keep_supervising_promoted_worker {
                if stop_signal_received().is_some() {
                    return Ok(EX_OK);
                }
                write_state(ctx, &plan, role.describe(), log, false)?;
                if stop_signal_received().is_some() {
                    return Ok(EX_OK);
                }
                let mut worker = OwnedObserverChild::spawn(&plan)
                    .with_context(|| format!("could not start {}", plan.program.display()))?;
                let code = supervise_promoted_worker(
                    &mut worker,
                    OBSERVER_GRACEFUL_DRAIN_TIMEOUT,
                    SUPERVISOR_POLL_INTERVAL,
                    stop_signal_received,
                )?;
                drop(signal_guard);
                Ok(code)
            } else {
                finish_unix_promotion_without_supervision(
                    ctx,
                    &plan,
                    &role,
                    signal_guard,
                    log,
                    stop_signal_received,
                    launch::exec,
                )
            }
        }
    }
}

#[cfg(windows)]
const MAX_PRIOR_RELEASE_SCAN_ENTRIES: usize = 64;

#[cfg(windows)]
struct WindowsReconcileTarget<'a> {
    layout: &'a Layout,
    invocation: &'a LegacyInvocation,
    pins: &'a Pins,
    current_release: &'a VerifiedRelease,
    platform: Platform,
}

#[cfg(windows)]
fn recovery_observer_plan(
    layout: &Layout,
    invocation: &LegacyInvocation,
    pins: &Pins,
    release: &VerifiedRelease,
    release_tag: &str,
) -> LaunchPlan {
    let mut recovery_pins = pins.clone();
    recovery_pins.node_release.tag = release_tag.to_string();
    recovery_pins.node_release.version = release_tag
        .strip_prefix('v')
        .unwrap_or(release_tag)
        .to_string();
    recovery_pins.node_release.worker_names_privacy_safe = false;
    let role = WorkerLaunchRole::Observer(
        "completing authenticated Windows shutdown durability recovery".to_string(),
    );
    launch::plan_for_role(layout, invocation, &recovery_pins, release, &role)
}

#[cfg(windows)]
fn run_windows_recovery_observer_drain(
    plan: &LaunchPlan,
    control: DesktopShutdownControl,
    executable: &Path,
    genesis: &Path,
    release_tag: Option<&str>,
    drain_timeout: Duration,
    poll_interval: Duration,
) -> Result<()> {
    let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
        plan,
        control,
        executable,
        genesis,
        release_tag,
    )?;
    let drain_result = observer.drain_gracefully_for_promotion(
        drain_timeout,
        poll_interval,
        &stop_signal_received,
    );
    let outcome = match drain_result {
        Ok(outcome) => outcome,
        Err(primary_error) => {
            return match cleanup_observer_if_live(&mut observer, PREP_CHILD_TERMINATE_TIMEOUT) {
                Ok(()) => Err(primary_error),
                Err(cleanup_error) => Err(primary_error.context(format!(
                    "Windows recovery observer cleanup also failed: {cleanup_error}"
                ))),
            };
        }
    };
    match outcome {
        ObserverDrainOutcome::Exited(status) => {
            if !status.success() {
                return Err(anyhow!(
                    "Windows recovery observer exited unsuccessfully ({status}) while proving pending shutdown durability; pending shutdown receipt preserved"
                ));
            }
            observer.verify_and_consume_clean_ack().context(
                "Windows recovery observer exited without a verified authenticated clean shutdown ACK; pending shutdown receipt preserved",
            )?;
            Ok(())
        }
        ObserverDrainOutcome::StoppedWhileDraining(Some(_)) => Err(anyhow!(
            "bridge stop interrupted Windows recovery observer drain; pending shutdown receipt preserved"
        )),
        ObserverDrainOutcome::StoppedWhileDraining(None) => {
            let primary = anyhow!(
                "bridge stop interrupted Windows recovery observer drain; pending shutdown receipt preserved"
            );
            match cleanup_observer_if_live(&mut observer, PREP_CHILD_TERMINATE_TIMEOUT) {
                Ok(()) => Err(primary),
                Err(cleanup_error) => Err(primary.context(format!(
                    "Windows recovery observer cleanup also failed: {cleanup_error}"
                ))),
            }
        }
        ObserverDrainOutcome::TimedOut => {
            let primary = anyhow!(
                "Windows recovery observer did not complete authenticated clean shutdown within {}s; pending shutdown receipt preserved",
                drain_timeout.as_secs()
            );
            match cleanup_observer_if_live(&mut observer, PREP_CHILD_TERMINATE_TIMEOUT) {
                Ok(()) => Err(primary),
                Err(cleanup_error) => Err(primary.context(format!(
                    "Windows recovery observer cleanup also failed: {cleanup_error}"
                ))),
            }
        }
    }
}

#[cfg(windows)]
fn find_matching_prior_verified_release(
    layout: &Layout,
    pins: &Pins,
    platform: Platform,
    control: &DesktopShutdownControl,
) -> Result<Option<(String, VerifiedRelease)>> {
    use std::collections::BTreeSet;

    let releases_dir = layout.releases_dir();
    let mut tried = BTreeSet::new();
    tried.insert(pins.node_release.tag.clone());

    if let Some(recorded_tag) = control.recorded_armed_release_tag()?
        && tried.insert(recorded_tag.clone())
        && let Ok(verified) =
            verify_cached_signed_release(&releases_dir, &recorded_tag, pins, platform)
        && control.receipt_matches(&verified.node, &verified.genesis)?
    {
        return Ok(Some((recorded_tag, verified)));
    }

    let entries = match fs::read_dir(&releases_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "cannot scan cached releases directory {}",
                    releases_dir.display()
                )
            });
        }
    };
    let mut candidate_tags = BTreeSet::new();
    for entry in entries.take(MAX_PRIOR_RELEASE_SCAN_ENTRIES) {
        let Ok(entry) = entry else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if tried.contains(&name) {
            continue;
        }
        let Some(version) = name.strip_prefix('v') else {
            continue;
        };
        if parse_version(version).is_none() || !version_at_least(version, (0, 8, 0)) {
            continue;
        }
        if let Ok(meta) = fs::symlink_metadata(entry.path())
            && !meta.file_type().is_symlink()
            && meta.file_type().is_dir()
        {
            candidate_tags.insert(name);
        }
    }

    for tag in candidate_tags {
        let Ok(verified) = verify_cached_signed_release(&releases_dir, &tag, pins, platform) else {
            continue;
        };
        if control.receipt_matches(&verified.node, &verified.genesis)? {
            return Ok(Some((tag, verified)));
        }
    }
    Ok(None)
}

#[cfg(windows)]
fn reconcile_windows_shutdown_receipt_with(
    target: &WindowsReconcileTarget<'_>,
    control: DesktopShutdownControl,
    require_clear_for_current: bool,
    log: &mut Log,
    mut drain_runner: impl FnMut(
        &LaunchPlan,
        DesktopShutdownControl,
        &VerifiedRelease,
        &str,
    ) -> Result<()>,
) -> Result<Option<DesktopShutdownControl>> {
    match control.lifecycle_state()? {
        DesktopShutdownLifecycleState::Clear => Ok(Some(control)),
        DesktopShutdownLifecycleState::AckOnly => {
            if require_clear_for_current {
                Err(anyhow!(
                    "unexpected ACK-only Windows shutdown residue exists without an armed receipt; refusing to bypass durability"
                ))
            } else {
                Ok(Some(control))
            }
        }
        DesktopShutdownLifecycleState::ArmedAndAcked => {
            if control.receipt_matches(
                &target.current_release.node,
                &target.current_release.genesis,
            )? {
                control.consume_existing_acked_receipt(
                    &target.current_release.node,
                    &target.current_release.genesis,
                )?;
                return Ok(Some(control));
            }
            let Some((prior_tag, prior_release)) = find_matching_prior_verified_release(
                target.layout,
                target.pins,
                target.platform,
                &control,
            )?
            else {
                return Err(anyhow!(
                    "pending Windows shutdown receipt/ACK does not match the pinned release {} or any owner-signed cached prior release; refusing to bypass durability",
                    target.pins.node_release.tag
                ));
            };
            log.info(&format!(
                "consuming verified clean Windows shutdown ACK for prior owner-signed release {prior_tag}"
            ));
            control.consume_existing_acked_receipt(&prior_release.node, &prior_release.genesis)?;
            Ok(Some(control))
        }
        DesktopShutdownLifecycleState::Armed => {
            if control.receipt_matches(
                &target.current_release.node,
                &target.current_release.genesis,
            )? {
                if !require_clear_for_current {
                    return Ok(Some(control));
                }
                log.info(&format!(
                    "proving pending Windows shutdown durability with pinned release {} before direct launch",
                    target.pins.node_release.tag
                ));
                let plan = recovery_observer_plan(
                    target.layout,
                    target.invocation,
                    target.pins,
                    target.current_release,
                    &target.pins.node_release.tag,
                );
                launch::check_autodiscovery(&plan)?;
                drain_runner(
                    &plan,
                    control,
                    target.current_release,
                    &target.pins.node_release.tag,
                )?;
                let after = desktop_shutdown_lifecycle_state(&target.layout.data_dir()).context(
                    "failed to verify cleared Windows shutdown receipt state after recovery",
                )?;
                ensure!(
                    after.is_clear(),
                    "Windows shutdown receipt remained non-clear ({after:?}) after recovery drain"
                );
                return Ok(None);
            }
            let Some((prior_tag, prior_release)) = find_matching_prior_verified_release(
                target.layout,
                target.pins,
                target.platform,
                &control,
            )?
            else {
                return Err(anyhow!(
                    "pending Windows shutdown receipt does not match the pinned release {} or any owner-signed cached prior release; refusing to bypass durability",
                    target.pins.node_release.tag
                ));
            };
            log.info(&format!(
                "running authenticated one-shot Windows durability recovery with prior owner-signed release {prior_tag} before upgrading to {}",
                target.pins.node_release.tag
            ));
            let plan = recovery_observer_plan(
                target.layout,
                target.invocation,
                target.pins,
                &prior_release,
                &prior_tag,
            );
            launch::check_autodiscovery(&plan)?;
            drain_runner(&plan, control, &prior_release, &prior_tag)?;
            let after = desktop_shutdown_lifecycle_state(&target.layout.data_dir()).context(
                "failed to verify cleared Windows shutdown receipt state after prior-release recovery",
            )?;
            ensure!(
                after.is_clear(),
                "Windows shutdown receipt remained non-clear ({after:?}) after prior-release recovery drain"
            );
            Ok(None)
        }
    }
}

#[cfg(windows)]
fn production_windows_recovery_drain(
    plan: &LaunchPlan,
    control: DesktopShutdownControl,
    recovery_release: &VerifiedRelease,
    recovery_tag: &str,
) -> Result<()> {
    let expected_version = recovery_tag.strip_prefix('v').unwrap_or(recovery_tag);
    release::probe_version(&recovery_release.node, expected_version)?;
    run_windows_recovery_observer_drain(
        plan,
        control,
        &recovery_release.node,
        &recovery_release.genesis,
        Some(recovery_tag),
        OBSERVER_GRACEFUL_DRAIN_TIMEOUT,
        SUPERVISOR_POLL_INTERVAL,
    )
}

#[cfg(windows)]
fn prepare_windows_shutdown_control_for_activation(
    ctx: &ActivationContext<'_>,
    log: &mut Log,
) -> Result<DesktopShutdownControl> {
    let platform = Platform::current()
        .ok_or_else(|| exit::refused("this platform has no v0.8 build to bridge to"))?;
    let control = DesktopShutdownControl::prepare(&ctx.layout.data_dir())?;
    let target = WindowsReconcileTarget {
        layout: ctx.layout,
        invocation: ctx.invocation,
        pins: ctx.pins,
        current_release: ctx.release,
        platform,
    };
    match reconcile_windows_shutdown_receipt_with(
        &target,
        control,
        false,
        log,
        production_windows_recovery_drain,
    )? {
        Some(control) => Ok(control),
        None => DesktopShutdownControl::prepare(&ctx.layout.data_dir()),
    }
}

#[cfg(windows)]
pub(crate) fn reconcile_windows_shutdown_receipt_if_present(
    layout: &Layout,
    invocation: &LegacyInvocation,
    pins: &Pins,
    release: &VerifiedRelease,
    platform: Platform,
    log: &mut Log,
) -> Result<()> {
    if !shutdown_control::may_have_pending_shutdown_state(&layout.data_dir())? {
        return Ok(());
    }
    let control = DesktopShutdownControl::prepare(&layout.data_dir())?;
    let target = WindowsReconcileTarget {
        layout,
        invocation,
        pins,
        current_release: release,
        platform,
    };
    let remaining = reconcile_windows_shutdown_receipt_with(
        &target,
        control,
        true,
        log,
        production_windows_recovery_drain,
    )?;
    drop(remaining);
    Ok(())
}

pub(crate) fn supervise_auto_activation(
    ctx: &ActivationContext<'_>,
    lock: layout::BridgeLock,
    log: &mut Log,
) -> Result<i32> {
    let enrollment = consent::enrollment(ctx.layout)?;
    let worker_mode = consent::read_worker_mode(ctx.layout)?;
    if let Some(observer_reason) = preflight_auto_activation_gate(
        enrollment,
        worker_mode,
        ctx.pins.shard_worker.is_some(),
        shard_policy::preflight_host_memory,
        log,
    )? {
        return launch_observer_directly(ctx, observer_reason, lock, log);
    }

    let candidates = consent::candidate_model_paths(ctx.layout, ctx.invocation, ctx.pins);

    #[cfg(unix)]
    {
        if cfg!(target_os = "macos") && ctx.invocation.kind == LegacyKind::Desktop {
            if let Some(_prep_lock) = layout::try_lock_prep(ctx.layout)? {
                match try_reuse_existing_candidates(ctx.layout, ctx.pins, &candidates, log)? {
                    Some(PrepareOutcome::ReusedExisting(_)) => {
                        let compute = consent::decide(ctx.layout, ctx.invocation, ctx.pins)?;
                        let role = shard_policy::resolve_worker_role(
                            ctx.layout,
                            ctx.pins,
                            &ctx.release.node,
                            &compute,
                            log,
                        )?;
                        let plan = launch::plan_for_role(
                            ctx.layout,
                            ctx.invocation,
                            ctx.pins,
                            ctx.release,
                            &role,
                        );
                        launch::check_autodiscovery(&plan)?;
                        write_state(ctx, &plan, role.describe(), log, true)?;
                        drop(lock);
                        return launch::exec(&plan);
                    }
                    Some(PrepareOutcome::SkippedOptOut) => {
                        return launch_observer_directly(
                            ctx,
                            "the operator turned compute contribution off".to_string(),
                            lock,
                            log,
                        );
                    }
                    _ => {}
                }
            }
            let preflight_observer_role = WorkerLaunchRole::Observer(
                "automatic compute activation is preparing the pinned model while serving as an observer"
                    .to_string(),
            );
            let preflight_observer_plan = launch::plan_for_role(
                ctx.layout,
                ctx.invocation,
                ctx.pins,
                ctx.release,
                &preflight_observer_role,
            );
            launch::check_autodiscovery(&preflight_observer_plan)?;
            let _signal_guard =
                SignalGuard::install().context("cannot install bridge signal handlers")?;
            if stop_signal_received().is_some() {
                return Ok(EX_OK);
            }
            drop(lock);
            let mut helper = OwnedDesktopHelperChild::spawn_for_context(ctx)
                .context("could not start macOS desktop pipe-EOF supervisor helper")?;
            let status = helper
                .wait_forwarding_stop(
                    SUPERVISOR_POLL_INTERVAL,
                    OBSERVER_GRACEFUL_DRAIN_TIMEOUT
                        + PREP_CHILD_TERMINATE_TIMEOUT
                        + Duration::from_secs(2),
                    &stop_signal_received,
                )
                .context("macOS desktop pipe-EOF supervisor helper stopped unexpectedly")?;
            return Ok(exit_code_for_status(status));
        }

        let signal_guard =
            SignalGuard::install().context("cannot install bridge signal handlers")?;
        supervise_in_process_unix(ctx, &candidates, lock, signal_guard, false, log)
    }

    #[cfg(windows)]
    {
        let observer_role = WorkerLaunchRole::Observer(
            "automatic compute activation is preparing the pinned model while serving as an observer"
                .to_string(),
        );
        let observer_plan = launch::plan_for_role(
            ctx.layout,
            ctx.invocation,
            ctx.pins,
            ctx.release,
            &observer_role,
        );
        launch::check_autodiscovery(&observer_plan)?;

        let shutdown_control = prepare_windows_shutdown_control_for_activation(ctx, log)?;
        write_state(ctx, &observer_plan, observer_role.describe(), log, true)?;
        let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
            &observer_plan,
            shutdown_control,
            &ctx.release.node,
            &ctx.release.genesis,
            Some(ctx.pins.node_release.tag.as_str()),
        )?;
        drop(lock);

        let outcome = supervise_loop_with_admission(
            ctx,
            &observer_plan,
            &mut observer,
            SuperviseTiming::production(PREP_CHILD_TERMINATE_TIMEOUT),
            log,
            stop_signal_received,
            |log| check_prep_admission(ctx, log),
            |_| OwnedPrepChild::spawn_for_layout(ctx.layout, &candidates),
            |log| resolve_post_prep(ctx, log),
        )?;

        match outcome {
            SupervisorOutcome::Exit(code) => Ok(code),
            SupervisorOutcome::Promote { plan, role } => {
                drop(observer);
                write_state(ctx, &plan, role.describe(), log, false)?;
                launch::exec(&plan)
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = candidates;
        launch_observer_directly(
            ctx,
            "automatic background model preparation is not supported on this platform".to_string(),
            lock,
            log,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::test_server;
    use crate::hashing::sha256_bytes;
    use crate::layout::test_support::{TempDir, fake_arc_dir};
    use crate::pins::ShardWorkerPin;
    use std::collections::BTreeMap;

    fn test_fixture(
        temp: &TempDir,
        kind: LegacyKind,
        model_body: &[u8],
    ) -> (
        Layout,
        LegacyInvocation,
        Pins,
        VerifiedRelease,
        ArchiveSummary,
    ) {
        let root = temp.path().join(".arc");
        let launcher = fake_arc_dir(&root);
        let data_dir = match kind {
            LegacyKind::Headless => {
                let dir = root.join("data");
                fs::create_dir_all(&dir).unwrap();
                dir
            }
            LegacyKind::Desktop => root.clone(),
        };
        let invocation = LegacyInvocation {
            kind,
            rpc: "127.0.0.1:9944".parse::<SocketAddr>().unwrap(),
            p2p_port: 9945,
            data_dir,
            seeds_file: None,
            genesis: None,
            model: None,
            community_mode: true,
        };
        let layout = layout::resolve(&launcher, &invocation, temp.path()).unwrap();
        layout::prepare(&layout).unwrap();
        let mut pins = Pins::embedded().unwrap();
        pins.node_release.worker_names_privacy_safe = true;
        pins.model.file_name = "tiny-pinned.gguf".to_string();
        pins.model.url = "https://example.invalid/tiny-pinned.gguf".to_string();
        pins.model.size = model_body.len() as u64;
        pins.model.sha256 = sha256_bytes(model_body);
        pins.shard_worker = Some(ShardWorkerPin {
            coordinator_url: "https://149.28.153.31".to_string(),
            coordinator_id: "f521309b041da7aefc742548bdc002c31b47183aacfbbbf245ded09845d0415b"
                .to_string(),
            transaction_domain: "3b9147e44d878646caf2d0729d06bd2e082b265e0525760595bd10605f37a10f"
                .to_string(),
            expected_model_id: "934efc12a2ed8372a944e5aaedf059a8a0f42c0906f6b2f1fb3626bdeb1ffa67"
                .to_string(),
            required_admitted_layers: 6,
        });
        let rel_dir = layout.releases_dir().join(&pins.node_release.tag);
        fs::create_dir_all(&rel_dir).unwrap();
        let release = VerifiedRelease {
            node: rel_dir.join("arc-node"),
            cli: rel_dir.join("arc-cli"),
            genesis: rel_dir.join("genesis.toml"),
            seeds: rel_dir.join("testnet-seeds.txt"),
            dir: rel_dir,
        };
        fs::write(&release.genesis, b"[chain]\nname = \"arc-test\"\n").unwrap();
        let archived = ArchiveSummary {
            path: layout.node_dir.join("v0.7-data-archive-0001.json"),
            generation: 1,
            entries: 1,
        };
        (layout, invocation, pins, release, archived)
    }

    fn tiny_model_bytes() -> Vec<u8> {
        (0..262_144_u32).map(|value| (value % 251) as u8).collect()
    }

    #[test]
    fn required_download_bytes_accounts_for_partial_and_margin() {
        assert_eq!(required_download_bytes(1000, 0, 500), 1500);
        assert_eq!(required_download_bytes(1000, 400, 500), 1100);
        assert_eq!(required_download_bytes(1000, 1200, 500), 500);
    }

    #[test]
    fn desktop_supervisor_args_validate_loopback_and_reject_seed_or_unknown_flags() {
        let parsed = DesktopSupervisorArgs::parse(&[
            OsString::from("--node-dir"),
            OsString::from("/tmp/node"),
            OsString::from("--legacy-data-dir"),
            OsString::from("/tmp/.arc"),
            OsString::from("--rpc"),
            OsString::from("127.0.0.1:9944"),
            OsString::from("--p2p-port"),
            OsString::from("9945"),
            OsString::from("--legacy-model"),
            OsString::from("/tmp/model.gguf"),
        ])
        .unwrap();
        assert_eq!(parsed.node_dir, Some(PathBuf::from("/tmp/node")));
        assert_eq!(parsed.legacy_data_dir, Some(PathBuf::from("/tmp/.arc")));
        assert_eq!(parsed.rpc, Some("127.0.0.1:9944".parse().unwrap()));
        assert_eq!(parsed.p2p_port, Some(9945));
        assert_eq!(parsed.legacy_model, Some(PathBuf::from("/tmp/model.gguf")));

        let non_loopback = DesktopSupervisorArgs::parse(&[
            OsString::from("--rpc"),
            OsString::from("0.0.0.0:9944"),
        ])
        .unwrap_err();
        assert_eq!(exit::code_for(&non_loopback), exit::EX_CONFIG);

        let zero_port =
            DesktopSupervisorArgs::parse(&[OsString::from("--p2p-port"), OsString::from("0")])
                .unwrap_err();
        assert_eq!(exit::code_for(&zero_port), exit::EX_USAGE);

        let seed_rejected = DesktopSupervisorArgs::parse(&[
            OsString::from("--validator-seed"),
            OsString::from("never-pass-seed"),
        ])
        .unwrap_err();
        assert_eq!(exit::code_for(&seed_rejected), exit::EX_USAGE);
    }

    #[test]
    fn finalize_stop_cleanup_preserves_every_fatal_teardown_failure() {
        let prep_only = finalize_stop_cleanup(
            Err(io::Error::other("prep cancel timed out")),
            Err(io::Error::other("observer reap timed out")),
            15,
        )
        .unwrap_err();
        assert!(prep_only.to_string().contains("prep cancel timed out"));
        assert!(prep_only.to_string().contains("observer reap timed out"));

        let observer_err = finalize_stop_cleanup(
            Ok(Some(())),
            Err(io::Error::other("observer still alive")),
            15,
        )
        .unwrap_err();
        assert!(observer_err.to_string().contains("observer still alive"));
    }

    #[test]
    fn prepare_reuses_existing_local_pinned_model_without_downloading() {
        let temp = TempDir::new("auto-reuse");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, invocation, pins, _, _) = test_fixture(&temp, kind, &body);
        let existing_dir = layout.root.join("models");
        fs::create_dir_all(&existing_dir).unwrap();
        let existing = existing_dir.join(&pins.model.file_name);
        fs::write(&existing, &body).unwrap();

        let server = test_server::serve(BTreeMap::new(), None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let candidates = consent::candidate_model_paths(&layout, &invocation, &pins);
        let mut log = Log::stderr_only();
        let outcome = prepare_model_once_with(
            &layout,
            &pins,
            &candidates,
            &fetcher,
            0,
            |_| Ok(10_000_000),
            &mut log,
        )
        .unwrap();
        assert_eq!(
            outcome,
            PrepareOutcome::ReusedExisting(layout::canonical_or_lexical(&existing))
        );
        assert!(server.requests.lock().unwrap().is_empty());
        assert!(!layout.consent_file().exists());
        assert_eq!(
            consent::verified_model(&layout, &pins).unwrap(),
            Some(layout::canonical_or_lexical(&existing))
        );
    }

    #[test]
    fn prepare_downloads_resumably_verifies_and_skips_on_explicit_opt_out() {
        let temp = TempDir::new("auto-download-resume");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, invocation, pins, _, _) = test_fixture(&temp, kind, &body);
        let mut files = BTreeMap::new();
        files.insert(pins.model.file_name.clone(), body.clone());
        let server = test_server::serve(files, Some(65_537));
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let candidates = consent::candidate_model_paths(&layout, &invocation, &pins);
        let mut log = Log::stderr_only();

        consent::write_consent(&layout, false).unwrap();
        let opted_out = prepare_model_once_with(
            &layout,
            &pins,
            &candidates,
            &fetcher,
            1024,
            |_| Ok(10_000_000),
            &mut log,
        )
        .unwrap();
        assert_eq!(opted_out, PrepareOutcome::SkippedOptOut);
        assert!(server.requests.lock().unwrap().is_empty());
        assert!(!layout.model_record().exists());

        fs::remove_file(layout.consent_file()).unwrap();
        let low_disk = prepare_model_once_with(
            &layout,
            &pins,
            &candidates,
            &fetcher,
            1024,
            |_| Ok(body.len() as u64),
            &mut log,
        )
        .unwrap_err();
        assert_eq!(exit::code_for(&low_disk), exit::EX_UNAVAILABLE);
        assert!(server.requests.lock().unwrap().is_empty());

        let downloaded = prepare_model_once_with(
            &layout,
            &pins,
            &candidates,
            &fetcher,
            1024,
            |_| Ok(body.len() as u64 + 10_000),
            &mut log,
        )
        .unwrap();
        let expected_dest =
            layout::canonical_or_lexical(&layout.model_destination(&pins.model.file_name));
        assert_eq!(
            downloaded,
            PrepareOutcome::Downloaded(expected_dest.clone())
        );
        assert_eq!(
            consent::verified_model(&layout, &pins).unwrap(),
            Some(expected_dest)
        );
        let requests = server.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(requests[1].contains("range=Some(65537)"), "{requests:?}");
        assert!(!layout.consent_file().exists());
    }

    #[test]
    fn prepare_rejects_corrupt_wrong_pin_concurrent_lock_and_symlink_targets() {
        let temp = TempDir::new("auto-reject");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, invocation, pins, _, _) = test_fixture(&temp, kind, &body);
        let mut wrong = body.clone();
        wrong[0] ^= 0xFF;
        let existing_dir = layout.root.join("models");
        fs::create_dir_all(&existing_dir).unwrap();
        let corrupt_local = existing_dir.join(&pins.model.file_name);
        fs::write(&corrupt_local, &wrong).unwrap();

        let mut bad_files = BTreeMap::new();
        bad_files.insert(pins.model.file_name.clone(), wrong.clone());
        let server = test_server::serve(bad_files, None);
        let fetcher = Fetcher::for_local_test_server(server.base.clone());
        let candidates = consent::candidate_model_paths(&layout, &invocation, &pins);
        let mut log = Log::stderr_only();

        let held_lock = layout::try_lock_prep(&layout).unwrap().unwrap();
        let busy = prepare_model_once_with(
            &layout,
            &pins,
            &candidates,
            &fetcher,
            0,
            |_| Ok(10_000_000),
            &mut log,
        )
        .unwrap();
        assert_eq!(busy, PrepareOutcome::Busy);
        drop(held_lock);

        let err = prepare_model_once_with(
            &layout,
            &pins,
            &candidates,
            &fetcher,
            0,
            |_| Ok(10_000_000),
            &mut log,
        )
        .unwrap_err();
        assert_eq!(exit::code_for(&err), exit::EX_CONFIG);
        assert_eq!(server.requests.lock().unwrap().len(), 1);
        assert!(!layout.model_record().exists());
        assert_eq!(
            fs::read(&corrupt_local).unwrap(),
            wrong,
            "existing user file must never be deleted or modified"
        );

        #[cfg(unix)]
        {
            let models_dir = layout.models_dir();
            layout::ensure_private_dir(&models_dir).unwrap();
            let outside = temp.path().join("outside.gguf");
            fs::write(&outside, &body).unwrap();
            let dest = layout.model_destination(&pins.model.file_name);
            std::os::unix::fs::symlink(&outside, &dest).unwrap();
            let sym_err = prepare_model_once_with(
                &layout,
                &pins,
                &candidates,
                &fetcher,
                0,
                |_| Ok(10_000_000),
                &mut log,
            )
            .unwrap_err();
            assert_eq!(exit::code_for(&sym_err), exit::EX_CONFIG);
            assert!(!layout.model_record().exists());
        }
    }

    #[test]
    fn prepare_model_args_and_owned_node_dir_reject_escapes_and_bad_flags() {
        let temp = TempDir::new("auto-args-validate");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, _, _, _, _) = test_fixture(&temp, kind, &body);

        let parsed = PrepareModelArgs::parse(&[
            OsString::from("--node-dir"),
            layout.node_dir.as_os_str().to_os_string(),
            OsString::from("--legacy-data-dir"),
            layout.legacy_data_dir.as_os_str().to_os_string(),
            OsString::from("--candidate"),
            OsString::from("/tmp/a.gguf"),
            OsString::from("--watch-stdin-eof"),
        ])
        .unwrap();
        assert_eq!(parsed.node_dir, Some(layout.node_dir.clone()));
        assert_eq!(parsed.legacy_data_dir, Some(layout.legacy_data_dir.clone()));
        assert_eq!(parsed.candidates, vec![PathBuf::from("/tmp/a.gguf")]);
        assert!(parsed.watch_stdin_eof);

        let bad_flag = PrepareModelArgs::parse(&[OsString::from("--bogus")]).unwrap_err();
        assert_eq!(exit::code_for(&bad_flag), exit::EX_USAGE);

        assert!(validate_owned_node_dir(&layout.root, &layout.node_dir).is_ok());

        let outside = temp.path().join("outside-node");
        fs::create_dir_all(&outside).unwrap();
        let escape = validate_owned_node_dir(&layout.root, &outside).unwrap_err();
        assert_eq!(exit::code_for(&escape), exit::EX_CONFIG);

        #[cfg(unix)]
        {
            let link = layout.nodes_dir().join("headless-symlink");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let sym = validate_owned_node_dir(&layout.root, &link).unwrap_err();
            assert_eq!(exit::code_for(&sym), exit::EX_CONFIG);
        }
    }

    fn ssh_put_string(out: &mut Vec<u8>, value: &[u8]) {
        let len = u32::try_from(value.len()).unwrap();
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(value);
    }

    fn test_sign_sshsig(message: &[u8], namespace: &str) -> (String, String) {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;
        use ed25519_dalek::{Signer as _, SigningKey};
        use sha2::{Digest as _, Sha512};

        let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let mut public_key_blob = Vec::new();
        ssh_put_string(&mut public_key_blob, b"ssh-ed25519");
        ssh_put_string(&mut public_key_blob, verifying_key.as_bytes());
        let openssh_public_key = format!("ssh-ed25519 {}", STANDARD.encode(&public_key_blob));

        let digest = Sha512::digest(message);
        let mut signed = Vec::new();
        signed.extend_from_slice(b"SSHSIG");
        ssh_put_string(&mut signed, namespace.as_bytes());
        ssh_put_string(&mut signed, b"");
        ssh_put_string(&mut signed, b"sha512");
        ssh_put_string(&mut signed, &digest);
        let raw_sig = signing_key.sign(&signed).to_bytes();

        let mut signature_blob = Vec::new();
        ssh_put_string(&mut signature_blob, b"ssh-ed25519");
        ssh_put_string(&mut signature_blob, &raw_sig);

        let mut outer = Vec::new();
        outer.extend_from_slice(b"SSHSIG");
        outer.extend_from_slice(&1u32.to_be_bytes());
        ssh_put_string(&mut outer, &public_key_blob);
        ssh_put_string(&mut outer, namespace.as_bytes());
        ssh_put_string(&mut outer, b"");
        ssh_put_string(&mut outer, b"sha512");
        ssh_put_string(&mut outer, &signature_blob);

        let armored = format!(
            "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
            STANDARD.encode(&outer)
        );
        (openssh_public_key, armored)
    }

    fn write_signed_cached_release(
        releases_dir: &Path,
        tag: &str,
        platform: Platform,
        pins: &mut Pins,
        assets: [&[u8]; 4],
    ) -> VerifiedRelease {
        let [node_bytes, cli_bytes, genesis_bytes, seeds_bytes] = assets;
        let dir = releases_dir.join(tag);
        fs::create_dir_all(&dir).unwrap();
        let node = dir.join(platform.node_asset());
        let cli = dir.join(platform.cli_asset());
        let genesis = dir.join(GENESIS_NAME);
        let seeds = dir.join(SEEDS_NAME);
        fs::write(&node, node_bytes).unwrap();
        fs::write(&cli, cli_bytes).unwrap();
        fs::write(&genesis, genesis_bytes).unwrap();
        fs::write(&seeds, seeds_bytes).unwrap();

        let manifest_text = format!(
            "# ARC release manifest v1\n# repository={}\n# tag={tag}\n# commit=1111111111111111111111111111111111111111\n{}  {}\n{}  {}\n{}  {GENESIS_NAME}\n{}  {SEEDS_NAME}\n",
            pins.repository,
            sha256_bytes(node_bytes),
            platform.node_asset(),
            sha256_bytes(cli_bytes),
            platform.cli_asset(),
            sha256_bytes(genesis_bytes),
            sha256_bytes(seeds_bytes),
        );
        let (public_key, signature) =
            test_sign_sshsig(manifest_text.as_bytes(), &pins.manifest_signer.namespace);
        pins.manifest_signer.public_key = public_key;
        fs::write(dir.join(MANIFEST_NAME), manifest_text.as_bytes()).unwrap();
        fs::write(dir.join(MANIFEST_SIGNATURE_NAME), signature.as_bytes()).unwrap();

        let canonical_dir = fs::canonicalize(&dir).unwrap();
        VerifiedRelease {
            node: canonical_dir.join(platform.node_asset()),
            cli: canonical_dir.join(platform.cli_asset()),
            genesis: canonical_dir.join(GENESIS_NAME),
            seeds: canonical_dir.join(SEEDS_NAME),
            dir: canonical_dir,
        }
    }

    #[test]
    fn preflight_gate_refuses_explicit_shard_without_pin_and_propagates_fatal_cleanup() {
        let mut log = Log::stderr_only();

        for enrollment in [
            ComputeEnrollment::DefaultEnrolled,
            ComputeEnrollment::ExplicitOptIn,
        ] {
            let err = preflight_auto_activation_gate(
                enrollment,
                WorkerModePreference::Shard,
                false,
                || unreachable!("missing shard pin must refuse before memory probe"),
                &mut log,
            )
            .unwrap_err();
            assert_eq!(exit::code_for(&err), exit::EX_CONFIG);
            assert!(
                format!("{err:#}").contains("explicit shard worker mode refused"),
                "{err:#}"
            );
        }

        let default_auto_no_pin = preflight_auto_activation_gate(
            ComputeEnrollment::DefaultEnrolled,
            WorkerModePreference::Auto,
            false,
            || unreachable!("default auto without shard pin stays observer without probing"),
            &mut log,
        )
        .unwrap();
        assert!(default_auto_no_pin.is_some());

        let opt_in_auto_no_pin = preflight_auto_activation_gate(
            ComputeEnrollment::ExplicitOptIn,
            WorkerModePreference::Auto,
            false,
            || unreachable!("opt-in auto without shard pin defers to full-worker fallback"),
            &mut log,
        )
        .unwrap();
        assert!(opt_in_auto_no_pin.is_none());

        let auto_low_ram = preflight_auto_activation_gate(
            ComputeEnrollment::DefaultEnrolled,
            WorkerModePreference::Auto,
            true,
            || Err(MemoryProbeError::Unavailable("only 8 GB RAM".to_string())),
            &mut log,
        )
        .unwrap();
        assert!(
            auto_low_ram
                .as_deref()
                .is_some_and(|reason| reason.contains("running as observer")),
            "{auto_low_ram:?}"
        );

        let shard_low_ram = preflight_auto_activation_gate(
            ComputeEnrollment::DefaultEnrolled,
            WorkerModePreference::Shard,
            true,
            || Err(MemoryProbeError::Unavailable("only 8 GB RAM".to_string())),
            &mut log,
        )
        .unwrap_err();
        assert_eq!(exit::code_for(&shard_low_ram), exit::EX_CONFIG);

        let fatal_cleanup = preflight_auto_activation_gate(
            ComputeEnrollment::DefaultEnrolled,
            WorkerModePreference::Auto,
            true,
            || {
                Err(MemoryProbeError::FatalCleanup(
                    shard_policy::TeardownFailure::new(
                        "host memory probe",
                        io::Error::other("simulated cleanup failure"),
                        None,
                    ),
                ))
            },
            &mut log,
        )
        .unwrap_err();
        assert_eq!(exit::code_for(&fatal_cleanup), exit::EX_SOFTWARE);
        assert!(
            format!("{fatal_cleanup:#}").contains("simulated cleanup failure"),
            "{fatal_cleanup:#}"
        );

        let full_mode = preflight_auto_activation_gate(
            ComputeEnrollment::ExplicitOptIn,
            WorkerModePreference::Full,
            false,
            || unreachable!("explicit full mode skips shard preflight"),
            &mut log,
        )
        .unwrap();
        assert!(full_mode.is_none());
    }

    #[test]
    fn resolve_post_prep_propagates_fatal_and_explicit_shard_errors() {
        let temp = TempDir::new("auto-post-prep-errors");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, invocation, pins, release, archived) = test_fixture(&temp, kind, &body);
        let address = "ab".repeat(32);
        let ctx = ActivationContext {
            layout: &layout,
            invocation: &invocation,
            pins: &pins,
            release: &release,
            archived: &archived,
            address: &address,
        };
        let model_path = layout.model_destination(&pins.model.file_name);
        layout::ensure_private_dir(&layout.models_dir()).unwrap();
        fs::write(&model_path, &body).unwrap();
        consent::verify_and_record_model(&layout, &pins, &model_path, |_| {}).unwrap();

        let mut log = Log::stderr_only();
        let fatal_err = resolve_post_prep_with(&ctx, &mut log, |_, _, _, _, _| {
            Err(shard_policy::fatal_cleanup_launch_refusal(
                shard_policy::TeardownFailure::new(
                    "header check",
                    io::Error::other("child remained alive"),
                    None,
                ),
            ))
        })
        .err()
        .unwrap();
        assert_eq!(exit::code_for(&fatal_err), exit::EX_SOFTWARE);
        assert!(
            format!("{fatal_err:#}").contains("child remained alive"),
            "{fatal_err:#}"
        );

        let shard_err = resolve_post_prep_with(&ctx, &mut log, |_, _, _, _, _| {
            Err(exit::refused(
                "explicit shard worker mode refused: below RAM floor",
            ))
        })
        .err()
        .unwrap();
        assert_eq!(exit::code_for(&shard_err), exit::EX_CONFIG);
        assert!(
            format!("{shard_err:#}").contains("explicit shard worker mode refused"),
            "{shard_err:#}"
        );

        let observer_outcome = resolve_post_prep_with(&ctx, &mut log, |_, _, _, _, _| {
            Ok(WorkerLaunchRole::Observer("low memory".to_string()))
        })
        .unwrap();
        assert!(matches!(
            observer_outcome,
            PostPrepResolution::StayObserver(ref reason) if reason == "low memory"
        ));

        consent::write_consent(&layout, false).unwrap();
        let opted_out = resolve_post_prep_with(&ctx, &mut log, |_, _, _, _, _| {
            unreachable!("explicit opt-out must short-circuit before role resolution")
        })
        .unwrap();
        assert!(matches!(opted_out, PostPrepResolution::OptedOut));
    }

    #[test]
    fn verify_cached_signed_release_accepts_owner_signed_prior_and_rejects_tampering() {
        let temp = TempDir::new("auto-cached-release");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, _, mut pins, _, _) = test_fixture(&temp, kind, &body);
        let platform = Platform::WindowsX86_64;
        let expected = write_signed_cached_release(
            &layout.releases_dir(),
            "v0.8.27",
            platform,
            &mut pins,
            [
                b"prior-node-binary".as_slice(),
                b"prior-cli-binary".as_slice(),
                b"[chain]\nname = \"prior\"\n".as_slice(),
                b"127.0.0.1:9945\n".as_slice(),
            ],
        );

        let verified =
            verify_cached_signed_release(&layout.releases_dir(), "v0.8.27", &pins, platform)
                .unwrap();
        assert_eq!(verified, expected);

        let traversal =
            verify_cached_signed_release(&layout.releases_dir(), "../v0.8.27", &pins, platform)
                .unwrap_err();
        assert_eq!(exit::code_for(&traversal), exit::EX_CONFIG);

        let old_major =
            verify_cached_signed_release(&layout.releases_dir(), "v0.7.15", &pins, platform)
                .unwrap_err();
        assert_eq!(exit::code_for(&old_major), exit::EX_CONFIG);

        let renamed_dir = layout.releases_dir().join("v0.8.26");
        fs::create_dir_all(&renamed_dir).unwrap();
        fs::copy(
            expected.dir.join(MANIFEST_NAME),
            renamed_dir.join(MANIFEST_NAME),
        )
        .unwrap();
        fs::copy(
            expected.dir.join(MANIFEST_SIGNATURE_NAME),
            renamed_dir.join(MANIFEST_SIGNATURE_NAME),
        )
        .unwrap();
        let wrong_tag =
            verify_cached_signed_release(&layout.releases_dir(), "v0.8.26", &pins, platform)
                .unwrap_err();
        assert_eq!(exit::code_for(&wrong_tag), exit::EX_CONFIG);
        assert!(
            format!("{wrong_tag:#}").contains("declares tag"),
            "{wrong_tag:#}"
        );

        let mut forged_manifest = fs::read(expected.dir.join(MANIFEST_NAME)).unwrap();
        let last = forged_manifest.len() - 2;
        forged_manifest[last] ^= 0x01;
        let forged_dir = layout.releases_dir().join("v0.8.25");
        fs::create_dir_all(&forged_dir).unwrap();
        fs::write(forged_dir.join(MANIFEST_NAME), &forged_manifest).unwrap();
        fs::copy(
            expected.dir.join(MANIFEST_SIGNATURE_NAME),
            forged_dir.join(MANIFEST_SIGNATURE_NAME),
        )
        .unwrap();
        let forged_err =
            verify_cached_signed_release(&layout.releases_dir(), "v0.8.25", &pins, platform)
                .unwrap_err();
        assert_eq!(exit::code_for(&forged_err), exit::EX_CONFIG);
        assert!(
            format!("{forged_err:#}").contains("not owner-signed"),
            "{forged_err:#}"
        );

        fs::write(&expected.node, b"tampered-node-binary").unwrap();
        let tampered_err =
            verify_cached_signed_release(&layout.releases_dir(), "v0.8.27", &pins, platform)
                .unwrap_err();
        assert_eq!(exit::code_for(&tampered_err), exit::EX_CONFIG);
        assert!(
            format!("{tampered_err:#}").contains("digest mismatch"),
            "{tampered_err:#}"
        );

        #[cfg(unix)]
        {
            let link_dir = layout.releases_dir().join("v0.8.24");
            std::os::unix::fs::symlink(&expected.dir, &link_dir).unwrap();
            let sym_err =
                verify_cached_signed_release(&layout.releases_dir(), "v0.8.24", &pins, platform)
                    .unwrap_err();
            assert_eq!(exit::code_for(&sym_err), exit::EX_CONFIG);
        }
    }

    #[test]
    fn run_prepare_model_command_rejects_mismatched_node_dir_binding() {
        let temp = TempDir::new("auto-bound-prepare");
        let body = tiny_model_bytes();
        let (layout, _, _, _, _) = test_fixture(&temp, LegacyKind::Desktop, &body);
        let alternate_legacy = temp.path().join("other").join(".arc");
        fs::create_dir_all(&alternate_legacy).unwrap();

        let err = run_prepare_model_command(
            &layout.launcher,
            &layout.root,
            &[
                OsString::from("--node-dir"),
                layout.node_dir.as_os_str().to_os_string(),
                OsString::from("--legacy-data-dir"),
                alternate_legacy.as_os_str().to_os_string(),
            ],
        )
        .unwrap_err();
        assert_eq!(exit::code_for(&err), exit::EX_CONFIG);
        assert!(
            format!("{err:#}").contains("does not match legacy data directory"),
            "{err:#}"
        );
    }

    #[test]
    fn production_supervise_timing_exit_classification_and_retry_admission_fail_closed() {
        assert_eq!(MAX_PREP_ATTEMPTS, 3);
        assert_eq!(
            PREP_RETRY_BACKOFFS,
            [Duration::from_secs(5), Duration::from_secs(15)]
        );
        assert_eq!(PREP_RETRY_COOLDOWN, Duration::from_secs(20 * 60));
        let prod = SuperviseTiming::production(OBSERVER_GRACEFUL_DRAIN_TIMEOUT);
        assert_eq!(prod.retry_backoffs, &PREP_RETRY_BACKOFFS);
        assert_eq!(prod.retry_cooldown, Duration::from_secs(20 * 60));
        assert_eq!(prod.poll_interval, SUPERVISOR_POLL_INTERVAL);
        assert_eq!(prod.drain_timeout, OBSERVER_GRACEFUL_DRAIN_TIMEOUT);
        assert_eq!(prod.stop_drain_timeout, OBSERVER_GRACEFUL_DRAIN_TIMEOUT);

        assert!(is_retryable_prep_exit_code(Some(exit::EX_TEMPFAIL)));
        assert!(is_retryable_prep_exit_code(Some(exit::EX_UNAVAILABLE)));
        for code in 0..=255 {
            assert_eq!(
                is_retryable_prep_exit_code(Some(code)),
                code == 69 || code == 75,
                "only unavailable (69) and temporary failure (75) may enter repeated preparation cycles; unexpected classification for {code}"
            );
        }
        for non_retryable in [
            None,
            Some(exit::EX_OK),
            Some(1),
            Some(exit::EX_USAGE),
            Some(exit::EX_SOFTWARE),
            Some(exit::EX_CONFIG),
        ] {
            assert!(
                !is_retryable_prep_exit_code(non_retryable),
                "exit code {non_retryable:?} must not be retryable"
            );
        }

        let temp = TempDir::new("auto-retry-admission");
        let body = tiny_model_bytes();
        let kind = if cfg!(windows) {
            LegacyKind::Desktop
        } else {
            LegacyKind::Headless
        };
        let (layout, invocation, pins, release, archived) = test_fixture(&temp, kind, &body);
        let address = "ab".repeat(32);
        let ctx = ActivationContext {
            layout: &layout,
            invocation: &invocation,
            pins: &pins,
            release: &release,
            archived: &archived,
            address: &address,
        };
        let mut log = Log::stderr_only();

        assert_eq!(
            check_prep_admission_with(&ctx, &mut log, || Ok(8 * shard_policy::GIB)).unwrap(),
            PrepAdmission::Allow
        );

        match check_prep_admission_with(&ctx, &mut log, || {
            Err(MemoryProbeError::Unavailable(
                "nominal RAM 8 GB is below the 16 GB shard worker requirement".to_string(),
            ))
        })
        .unwrap()
        {
            PrepAdmission::StayObserver(reason) => {
                assert!(reason.contains("host memory did not qualify"), "{reason}");
            }
            other => panic!("expected StayObserver, got {other:?}"),
        }

        let fatal = check_prep_admission_with(&ctx, &mut log, || {
            Err(MemoryProbeError::FatalCleanup(
                shard_policy::TeardownFailure::new(
                    "host memory probe",
                    io::Error::other("simulated retry probe teardown failure"),
                    None,
                ),
            ))
        })
        .unwrap_err();
        assert_eq!(exit::code_for(&fatal), exit::EX_SOFTWARE);

        consent::write_worker_mode(&layout, WorkerModePreference::Shard).unwrap();
        let shard_refused = check_prep_admission_with(&ctx, &mut log, || {
            Err(MemoryProbeError::Unavailable("only 8 GB RAM".to_string()))
        })
        .unwrap_err();
        assert_eq!(exit::code_for(&shard_refused), exit::EX_CONFIG);

        fs::write(layout.worker_mode_file(), b"invalid\n").unwrap();
        match check_prep_admission_with(&ctx, &mut log, || {
            unreachable!("invalid worker mode must fail closed before probing memory")
        })
        .unwrap()
        {
            PrepAdmission::ConfigError(reason) => {
                assert!(reason.contains("invalid compute worker mode"), "{reason}");
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }
        let _ = fs::remove_file(layout.worker_mode_file());

        fs::write(layout.consent_file(), b"maybe\n").unwrap();
        match check_prep_admission_with(&ctx, &mut log, || {
            unreachable!("invalid consent must fail closed before probing memory")
        })
        .unwrap()
        {
            PrepAdmission::ConfigError(reason) => {
                assert!(reason.contains("invalid compute consent"), "{reason}");
            }
            other => panic!("expected ConfigError, got {other:?}"),
        }

        consent::write_consent(&layout, false).unwrap();
        assert_eq!(
            check_prep_admission_with(&ctx, &mut log, || {
                unreachable!("explicit opt-out must suppress preparation before probing memory")
            })
            .unwrap(),
            PrepAdmission::OptedOut
        );

        let mut unsafe_pins = pins.clone();
        unsafe_pins.node_release.worker_names_privacy_safe = false;
        let unsafe_ctx = ActivationContext {
            pins: &unsafe_pins,
            ..ctx
        };
        let _ = fs::remove_file(layout.consent_file());
        match check_prep_admission_with(&unsafe_ctx, &mut log, || {
            unreachable!("unsafe pin must stay observer before probing memory")
        })
        .unwrap()
        {
            PrepAdmission::StayObserver(reason) => {
                assert!(reason.contains("privacy-safe"), "{reason}");
            }
            other => panic!("expected StayObserver, got {other:?}"),
        }
    }

    #[cfg(unix)]
    mod unix_supervisor_tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU32};

        fn write_exec(path: &Path, body: &str) {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, body.as_bytes()).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn wait_for_file(path: &Path, timeout: Duration) {
            let started = Instant::now();
            while !path.exists() {
                assert!(
                    started.elapsed() < timeout,
                    "timed out waiting for {}",
                    path.display()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn assert_pid_gone(pid: libc::pid_t) {
            let started = Instant::now();
            loop {
                let rc = unsafe { libc::kill(pid, 0) };
                if rc == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    return;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(3),
                    "child pid {pid} still alive after cleanup"
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        fn fake_observer_plan(layout: &Layout, script: &Path) -> LaunchPlan {
            LaunchPlan {
                program: script.to_path_buf(),
                args: Vec::new(),
                cwd: layout.node_dir.clone(),
                home: layout.node_home(),
                community: true,
                shard_worker: false,
                compute_model: None,
                observer_no_model_autodiscovery: false,
            }
        }

        #[test]
        fn observer_starts_immediately_and_drains_gracefully_before_partial_shard_promotion() {
            let temp = TempDir::new("auto-sup-promote");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "ab".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ready_file = temp.path().join("observer-ready");
            let drained_file = temp.path().join("observer-drained");
            let observer_script = temp.path().join("fake-observer.sh");
            write_exec(
                &observer_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf drained > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    drained_file.display(),
                    ready_file.display()
                ),
            );
            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let prep_script = temp.path().join("fake-prep.sh");
            write_exec(&prep_script, "#!/bin/sh\nsleep 0.1\nexit 0\n");

            let observer_plan = fake_observer_plan(&layout, &observer_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            wait_for_file(&ready_file, Duration::from_secs(2));

            let mut log = Log::stderr_only();
            let expected_pin = pins.shard_worker.clone().unwrap();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            assert_eq!(
                fs::read_to_string(&drained_file).unwrap(),
                "drained",
                "observer must receive graceful SIGTERM and flush before promotion"
            );
            assert!(
                observer.try_wait().unwrap().is_some(),
                "observer must have exited before worker launch"
            );
            match outcome {
                SupervisorOutcome::Promote { plan, role } => {
                    assert!(role.is_community_shard());
                    let args: Vec<String> = plan
                        .args
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect();
                    assert!(args.contains(&"--community-shard-worker".to_string()));
                    assert!(args.contains(&"--threads".to_string()));
                    assert!(args.contains(&"1".to_string()));
                }
                other => panic!("expected Promote, got {other:?}"),
            }
        }

        #[test]
        fn failed_nonzero_and_signal_observer_exits_during_promotion_drain_refuse_promotion() {
            let temp = TempDir::new("auto-sup-bad-drain");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "23".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let prep_script = temp.path().join("ok-prep.sh");
            write_exec(&prep_script, "#!/bin/sh\nexit 0\n");

            let expected_pin = pins.shard_worker.clone().unwrap();
            for (label, trap_action) in [("nonzero", "exit 17"), ("signal", "kill -KILL $$")] {
                let ready_file = temp.path().join(format!("ready-{label}"));
                let observer_script = temp.path().join(format!("bad-observer-{label}.sh"));
                write_exec(
                    &observer_script,
                    &format!(
                        "#!/bin/sh\ntrap '{trap_action}' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                        ready_file.display()
                    ),
                );
                let observer_plan = fake_observer_plan(&layout, &observer_script);
                let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
                let obs_pid = observer.id() as libc::pid_t;
                wait_for_file(&ready_file, Duration::from_secs(2));

                let mut log = Log::stderr_only();
                let err = supervise_loop(
                    &ctx,
                    &observer_plan,
                    &mut observer,
                    SuperviseTiming {
                        retry_backoffs: &[Duration::from_millis(20)],
                        retry_cooldown: Duration::from_secs(60),
                        poll_interval: Duration::from_millis(15),
                        drain_timeout: Duration::from_secs(5),
                        stop_drain_timeout: Duration::from_secs(5),
                    },
                    &mut log,
                    || None,
                    |_| {
                        let mut cmd = std::process::Command::new(&prep_script);
                        OwnedPrepChild::spawn_command(&mut cmd)
                    },
                    |_| {
                        let role = WorkerLaunchRole::CommunityShardWorker {
                            model: model_path.clone(),
                            pin: Box::new(expected_pin.clone()),
                            max_working_set_bytes: 8 * shard_policy::GIB,
                            admitted_max_resident_layers: 6,
                        };
                        let plan =
                            launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                        Ok(PostPrepResolution::Ready { plan, role })
                    },
                )
                .unwrap_err();
                let message = err.to_string();
                assert!(
                    message.contains("exited unsuccessfully")
                        && message.contains("refusing worker promotion"),
                    "{label}: {err:#}"
                );
                assert_pid_gone(obs_pid);
                let state = BridgeState::read(&layout.state_file()).unwrap();
                assert!(
                    state.compute.contains("refusing worker promotion"),
                    "{label}: {}",
                    state.compute
                );
            }
        }

        #[test]
        fn callback_error_in_on_prep_succeeded_stops_and_joins_live_observer_preserving_error() {
            let temp = TempDir::new("auto-sup-callback-err");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "45".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ready_file = temp.path().join("cb-obs-ready");
            let drained_file = temp.path().join("cb-obs-drained");
            let observer_script = temp.path().join("cb-obs.sh");
            write_exec(
                &observer_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf cleaned > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    drained_file.display(),
                    ready_file.display()
                ),
            );
            let prep_script = temp.path().join("ok-prep.sh");
            write_exec(&prep_script, "#!/bin/sh\nexit 0\n");

            let observer_plan = fake_observer_plan(&layout, &observer_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&ready_file, Duration::from_secs(2));

            let mut log = Log::stderr_only();
            let err = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| Err(anyhow!("simulated post-prep callback failure")),
            )
            .unwrap_err();

            assert!(
                format!("{err:#}").contains("simulated post-prep callback failure"),
                "{err:#}"
            );
            assert_eq!(fs::read_to_string(&drained_file).unwrap(), "cleaned");
            assert!(observer.try_wait().unwrap().is_some());
            assert_pid_gone(obs_pid);
        }

        #[test]
        fn stop_signal_preserves_fatal_cleanup_failures_and_drop_prevents_leaks() {
            let temp = TempDir::new("auto-sup-fatal-stop");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "67".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let obs_ready = temp.path().join("obs-ready");
            let observer_script = temp.path().join("obs.sh");
            write_exec(
                &observer_script,
                &format!(
                    "#!/bin/sh\ntrap 'exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    obs_ready.display()
                ),
            );
            let prep_pid_file = temp.path().join("prep-child.pid");
            let prep_script = temp.path().join("slow-prep.sh");
            write_exec(
                &prep_script,
                &format!(
                    "#!/bin/sh\nsleep 30 &\nprintf '%s\\n' \"$!\" > \"{}\"\nwait\n",
                    prep_pid_file.display()
                ),
            );

            let observer_plan = fake_observer_plan(&layout, &observer_script);
            let obs_pid: libc::pid_t;
            {
                let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
                obs_pid = observer.id() as libc::pid_t;
                observer.set_inject_stop_error("simulated observer teardown error");
                wait_for_file(&obs_ready, Duration::from_secs(2));

                let stop_flag = Arc::new(AtomicBool::new(false));
                let trigger_flag = Arc::clone(&stop_flag);
                let trigger_pid_file = prep_pid_file.clone();
                std::thread::spawn(move || {
                    wait_for_file(&trigger_pid_file, Duration::from_secs(3));
                    trigger_flag.store(true, Ordering::SeqCst);
                });

                let mut log = Log::stderr_only();
                let err = supervise_loop(
                    &ctx,
                    &observer_plan,
                    &mut observer,
                    SuperviseTiming {
                        retry_backoffs: &[Duration::from_millis(20)],
                        retry_cooldown: Duration::from_secs(60),
                        poll_interval: Duration::from_millis(15),
                        drain_timeout: Duration::from_secs(5),
                        stop_drain_timeout: Duration::from_secs(5),
                    },
                    &mut log,
                    || stop_flag.load(Ordering::SeqCst).then_some(libc::SIGTERM),
                    |_| {
                        let mut cmd = std::process::Command::new(&prep_script);
                        let mut child = OwnedPrepChild::spawn_command(&mut cmd)?;
                        child.set_inject_cancel_error("simulated prep cancel error");
                        Ok(child)
                    },
                    |_| unreachable!("stop must not reach post-prep"),
                )
                .unwrap_err();
                let rendered = format!("{err:#}");
                assert!(
                    rendered.contains("simulated prep cancel error"),
                    "{rendered}"
                );
                assert!(
                    rendered.contains("simulated observer teardown error"),
                    "{rendered}"
                );
            }
            assert_pid_gone(obs_pid);
            let prep_grandchild: libc::pid_t = fs::read_to_string(&prep_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_pid_gone(prep_grandchild);
        }

        #[test]
        fn prep_spawn_error_exhausts_retries_honestly_and_drop_stops_unjoined_observer() {
            let temp = TempDir::new("auto-sup-spawn-err");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "78".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let release_file = temp.path().join("release-spawn-err");
            let observer_script = temp.path().join("obs.sh");
            write_exec(
                &observer_script,
                &format!(
                    "#!/bin/sh\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 0\n",
                    release_file.display()
                ),
            );
            let state_path = layout.state_file();
            let trigger_release = release_file.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state.compute.contains("could not start model preparation")
                    {
                        let _ = fs::write(&trigger_release, b"go");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                let _ = fs::write(&trigger_release, b"timeout");
            });

            let observer_plan = fake_observer_plan(&layout, &observer_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let attempts = Arc::new(AtomicU32::new(0));
            let seen_attempts = Arc::clone(&attempts);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |_| {
                    seen_attempts.fetch_add(1, Ordering::SeqCst);
                    Err(PrepSpawnError::Retryable(io::Error::new(
                        io::ErrorKind::NotFound,
                        "simulated prep spawn failure",
                    )))
                },
                |_| unreachable!("failed prep spawn must not succeed"),
            )
            .unwrap();
            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(attempts.load(Ordering::SeqCst), MAX_PREP_ATTEMPTS);

            let drop_ready = temp.path().join("drop-obs-ready");
            let drop_drained = temp.path().join("drop-obs-drained");
            let drop_script = temp.path().join("drop-obs.sh");
            write_exec(
                &drop_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf dropped > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    drop_drained.display(),
                    drop_ready.display()
                ),
            );
            let drop_plan = fake_observer_plan(&layout, &drop_script);
            let dropped_pid: libc::pid_t;
            {
                let dropped_observer = OwnedObserverChild::spawn(&drop_plan).unwrap();
                dropped_pid = dropped_observer.id() as libc::pid_t;
                wait_for_file(&drop_ready, Duration::from_secs(2));
            }
            assert_pid_gone(dropped_pid);
            assert_eq!(fs::read_to_string(&drop_drained).unwrap(), "dropped");
        }

        #[test]
        fn pipe_eof_cancels_prep_drains_observer_and_drains_promoted_worker_cleanly() {
            use std::io::Read as _;

            let temp = TempDir::new("auto-sup-pipe-eof");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Desktop, &body);
            let address = "89".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };

            let (mut pipe_reader, pipe_writer) = io::pipe().unwrap();

            let eof_signal = Arc::new(AtomicI32::new(0));
            let watcher_signal = Arc::clone(&eof_signal);
            let watcher = std::thread::spawn(move || {
                let mut buf = [0u8; 16];
                loop {
                    match pipe_reader.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            watcher_signal.store(libc::SIGTERM, Ordering::SeqCst);
                            return;
                        }
                        Ok(_) => {}
                    }
                }
            });

            let obs_ready = temp.path().join("eof-obs-ready");
            let obs_drained = temp.path().join("eof-obs-drained");
            let obs_script = temp.path().join("eof-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf eof-drained > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    obs_drained.display(),
                    obs_ready.display()
                ),
            );
            let prep_pid_file = temp.path().join("eof-prep.pid");
            let prep_script = temp.path().join("eof-prep.sh");
            write_exec(
                &prep_script,
                &format!(
                    "#!/bin/sh\nsleep 30 &\nprintf '%s\\n' \"$!\" > \"{}\"\nwait\n",
                    prep_pid_file.display()
                ),
            );

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&obs_ready, Duration::from_secs(2));

            let closer_pid_file = prep_pid_file.clone();
            std::thread::spawn(move || {
                wait_for_file(&closer_pid_file, Duration::from_secs(3));
                drop(pipe_writer);
            });

            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || {
                    let sig = eof_signal.load(Ordering::SeqCst);
                    (sig != 0).then_some(sig)
                },
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("pipe EOF must cancel prep"),
            )
            .unwrap();
            watcher.join().unwrap();

            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(fs::read_to_string(&obs_drained).unwrap(), "eof-drained");
            assert_pid_gone(obs_pid);
            let prep_grandchild: libc::pid_t = fs::read_to_string(&prep_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_pid_gone(prep_grandchild);

            let worker_ready = temp.path().join("eof-worker-ready");
            let worker_drained = temp.path().join("eof-worker-drained");
            let worker_script = temp.path().join("eof-worker.sh");
            write_exec(
                &worker_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf worker-drained > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    worker_drained.display(),
                    worker_ready.display()
                ),
            );
            let worker_plan = fake_observer_plan(&layout, &worker_script);
            let mut worker = OwnedObserverChild::spawn(&worker_plan).unwrap();
            let worker_pid = worker.id() as libc::pid_t;
            wait_for_file(&worker_ready, Duration::from_secs(2));

            let worker_stop = Arc::new(AtomicBool::new(false));
            let worker_stop_trigger = Arc::clone(&worker_stop);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                worker_stop_trigger.store(true, Ordering::SeqCst);
            });
            let code = supervise_promoted_worker(
                &mut worker,
                Duration::from_secs(5),
                Duration::from_millis(15),
                || worker_stop.load(Ordering::SeqCst).then_some(libc::SIGTERM),
            )
            .unwrap();
            assert_eq!(code, 0);
            assert_eq!(
                fs::read_to_string(&worker_drained).unwrap(),
                "worker-drained"
            );
            assert_pid_gone(worker_pid);
        }

        #[test]
        fn stop_signal_cancels_owned_prep_tree_and_drains_observer_without_orphans() {
            let temp = TempDir::new("auto-sup-cancel");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "cd".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let obs_ready = temp.path().join("obs-ready");
            let obs_drained = temp.path().join("obs-drained");
            let observer_script = temp.path().join("obs.sh");
            write_exec(
                &observer_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf ok > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    obs_drained.display(),
                    obs_ready.display()
                ),
            );
            let prep_pid_file = temp.path().join("prep-child.pid");
            let prep_script = temp.path().join("slow-prep.sh");
            write_exec(
                &prep_script,
                &format!(
                    "#!/bin/sh\nsleep 30 &\nprintf '%s\\n' \"$!\" > \"{}\"\nwait\n",
                    prep_pid_file.display()
                ),
            );

            let observer_plan = fake_observer_plan(&layout, &observer_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            wait_for_file(&obs_ready, Duration::from_secs(2));

            let stop_flag = Arc::new(AtomicBool::new(false));
            let trigger_flag = Arc::clone(&stop_flag);
            let trigger_pid_file = prep_pid_file.clone();
            std::thread::spawn(move || {
                wait_for_file(&trigger_pid_file, Duration::from_secs(3));
                trigger_flag.store(true, Ordering::SeqCst);
            });

            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || stop_flag.load(Ordering::SeqCst).then_some(libc::SIGTERM),
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("cancelled prep must not succeed"),
            )
            .unwrap();

            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(fs::read_to_string(&obs_drained).unwrap(), "ok");
            let grandchild_pid: libc::pid_t = fs::read_to_string(&prep_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_pid_gone(grandchild_pid);
        }

        #[test]
        fn observer_exit_during_slow_prep_cancels_owned_prep_tree_and_propagates_code() {
            let temp = TempDir::new("auto-sup-obs-exit");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "12".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let prep_pid_file = temp.path().join("prep-grandchild.pid");
            let prep_script = temp.path().join("slow-prep.sh");
            write_exec(
                &prep_script,
                &format!(
                    "#!/bin/sh\nsleep 30 &\nprintf '%s\\n' \"$!\" > \"{}\"\nwait\n",
                    prep_pid_file.display()
                ),
            );
            let obs_script = temp.path().join("crash-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 42\n",
                    prep_pid_file.display()
                ),
            );

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("observer exited before prep finished"),
            )
            .unwrap();

            assert_eq!(outcome, SupervisorOutcome::Exit(42));
            let grandchild_pid: libc::pid_t = fs::read_to_string(&prep_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_pid_gone(grandchild_pid);
        }

        #[test]
        fn observer_that_ignores_sigterm_is_never_force_killed_to_promote() {
            let temp = TempDir::new("auto-sup-no-sigkill-promote");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "34".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ready_file = temp.path().join("stubborn-ready");
            let release_file = temp.path().join("stubborn-release");
            let obs_script = temp.path().join("stubborn-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\ntrap '' TERM\nprintf ready > \"{}\"\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 0\n",
                    ready_file.display(),
                    release_file.display()
                ),
            );
            let prep_script = temp.path().join("ok-prep.sh");
            write_exec(&prep_script, "#!/bin/sh\nexit 0\n");

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            wait_for_file(&ready_file, Duration::from_secs(2));

            let release_trigger = release_file.clone();
            let state_path = layout.state_file();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state
                            .compute
                            .contains("did not drain cleanly for promotion")
                    {
                        let _ = fs::write(&release_trigger, b"go");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                let _ = fs::write(&release_trigger, b"timeout");
            });

            let expected_pin = pins.shard_worker.clone().unwrap();
            let model_path = layout.model_destination(&pins.model.file_name);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_millis(120),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(
                fs::read_to_string(&release_file).unwrap(),
                "go",
                "observer must remain alive without SIGKILL until released cleanly"
            );
            let state = BridgeState::read(&layout.state_file()).unwrap();
            assert!(
                state
                    .compute
                    .contains("did not drain cleanly for promotion"),
                "{}",
                state.compute
            );
        }

        #[test]
        fn prep_retries_exhaust_honestly_and_opt_out_during_prep_stays_observer() {
            let temp = TempDir::new("auto-sup-retry-optout");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "ef".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let fail_prep = temp.path().join("fail-prep.sh");
            write_exec(
                &fail_prep,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_UNAVAILABLE),
            );
            let release_retry = temp.path().join("release-retry");
            let obs_script = temp.path().join("gated-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 0\n",
                    release_retry.display()
                ),
            );

            let state_path = layout.state_file();
            let release_trigger = release_retry.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state.compute.contains("failed after 3 attempts")
                    {
                        let _ = fs::write(&release_trigger, b"go");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                let _ = fs::write(&release_trigger, b"timeout");
            });

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let attempts = Arc::new(AtomicU32::new(0));
            let seen_attempts = Arc::clone(&attempts);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |_| {
                    seen_attempts.fetch_add(1, Ordering::SeqCst);
                    let mut cmd = std::process::Command::new(&fail_prep);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("failing prep must not reach post-prep resolution"),
            )
            .unwrap();

            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(attempts.load(Ordering::SeqCst), MAX_PREP_ATTEMPTS);
            let state = BridgeState::read(&layout.state_file()).unwrap();
            assert!(
                state.compute.contains("failed after 3 attempts"),
                "{}",
                state.compute
            );

            consent::write_consent(&layout, false).unwrap();
            let _ = fs::remove_file(&release_retry);
            let state_path2 = layout.state_file();
            let release_trigger2 = release_retry.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path2)
                        && state.compute == "off: the operator turned compute contribution off"
                    {
                        let _ = fs::write(&release_trigger2, b"go");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                let _ = fs::write(&release_trigger2, b"timeout");
            });
            let mut observer_opt_out = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let opt_out_attempts = Arc::new(AtomicU32::new(0));
            let seen_opt_out = Arc::clone(&opt_out_attempts);
            let outcome2 = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer_opt_out,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |_| {
                    seen_opt_out.fetch_add(1, Ordering::SeqCst);
                    let mut cmd = std::process::Command::new(&fail_prep);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!(),
            )
            .unwrap();
            assert_eq!(outcome2, SupervisorOutcome::Exit(0));
            assert_eq!(opt_out_attempts.load(Ordering::SeqCst), 0);
            let state2 = BridgeState::read(&layout.state_file()).unwrap();
            assert_eq!(
                state2.compute,
                "off: the operator turned compute contribution off"
            );
        }

        #[test]
        fn owned_desktop_helper_pipe_eof_and_stop_forwarding_drain_descendants_without_fd_leak() {
            let temp = TempDir::new("auto-desktop-helper-eof");
            let child_pid_file = temp.path().join("helper-descendant.pid");
            let cleaned_file = temp.path().join("helper-eof-cleaned");
            let helper_script = temp.path().join("fake-helper-eof.sh");
            write_exec(
                &helper_script,
                &format!(
                    "#!/bin/sh\nsleep 30 </dev/null &\nchild=$!\nprintf '%s\\n' \"$child\" > \"{}\"\ncat >/dev/null\nkill -TERM \"$child\" 2>/dev/null || true\nwait \"$child\" 2>/dev/null || true\nprintf eof-cleaned > \"{}\"\nexit 0\n",
                    child_pid_file.display(),
                    cleaned_file.display()
                ),
            );

            let mut cmd = std::process::Command::new(&helper_script);
            let mut helper = OwnedDesktopHelperChild::spawn_command(&mut cmd).unwrap();
            wait_for_file(&child_pid_file, Duration::from_secs(3));

            let mut sibling = std::process::Command::new("/bin/sh")
                .args(["-c", "sleep 30"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();

            helper.stdin_keepalive = None;
            let started = Instant::now();
            let status = loop {
                if let Some(status) = helper.try_wait().unwrap() {
                    break status;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(3),
                    "helper did not observe real stdin pipe EOF while sibling process ran"
                );
                std::thread::sleep(Duration::from_millis(15));
            };
            let _ = sibling.kill();
            let _ = sibling.wait();
            assert!(status.success(), "{status}");
            assert_eq!(fs::read_to_string(&cleaned_file).unwrap(), "eof-cleaned");
            let descendant_pid: libc::pid_t = fs::read_to_string(&child_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_pid_gone(descendant_pid);

            let fwd_pid_file = temp.path().join("helper-fwd.pid");
            let fwd_cleaned = temp.path().join("helper-fwd-cleaned");
            let fwd_script = temp.path().join("fake-helper-fwd.sh");
            write_exec(
                &fwd_script,
                &format!(
                    "#!/bin/sh\nsleep 30 </dev/null &\nchild=$!\ntrap 'kill -TERM \"$child\" 2>/dev/null || true; wait \"$child\" 2>/dev/null || true; printf fwd-cleaned > \"{}\"; exit 0' TERM\nprintf '%s\\n' \"$child\" > \"{}\"\nwhile true; do sleep 1; done\n",
                    fwd_cleaned.display(),
                    fwd_pid_file.display()
                ),
            );
            let mut fwd_cmd = std::process::Command::new(&fwd_script);
            let mut fwd_helper = OwnedDesktopHelperChild::spawn_command(&mut fwd_cmd).unwrap();
            wait_for_file(&fwd_pid_file, Duration::from_secs(3));
            let stop_flag = Arc::new(AtomicBool::new(false));
            let trigger = Arc::clone(&stop_flag);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                trigger.store(true, Ordering::SeqCst);
            });
            let fwd_status = fwd_helper
                .wait_forwarding_stop(Duration::from_millis(15), Duration::from_secs(3), &|| {
                    stop_flag.load(Ordering::SeqCst).then_some(libc::SIGTERM)
                })
                .unwrap();
            assert!(fwd_status.success(), "{fwd_status}");
            assert_eq!(fs::read_to_string(&fwd_cleaned).unwrap(), "fwd-cleaned");
            let fwd_descendant: libc::pid_t = fs::read_to_string(&fwd_pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            assert_pid_gone(fwd_descendant);
        }

        #[test]
        fn stop_during_stalled_promotion_drain_uses_single_budget_without_double_wait() {
            let temp = TempDir::new("auto-sup-single-drain-budget");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "56".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ready_file = temp.path().join("stalled-ready");
            let obs_script = temp.path().join("stalled-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\ntrap '' TERM\nprintf ready > \"{}\"\nexec sleep 30\n",
                    ready_file.display()
                ),
            );
            let prep_script = temp.path().join("ok-prep.sh");
            write_exec(&prep_script, "#!/bin/sh\nexit 0\n");

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&ready_file, Duration::from_secs(2));

            let promotion_ready = std::cell::Cell::new(false);
            let stop_observed_during_drain = std::cell::Cell::new(false);

            let expected_pin = pins.shard_worker.clone().unwrap();
            let model_path = layout.model_destination(&pins.model.file_name);
            let mut log = Log::stderr_only();
            let started = Instant::now();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_millis(150),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || {
                    let stopped = promotion_ready.get();
                    stop_observed_during_drain.set(stopped);
                    stopped.then_some(libc::SIGTERM)
                },
                |_| {
                    let mut cmd = std::process::Command::new(&prep_script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    promotion_ready.set(true);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();
            let elapsed = started.elapsed();
            assert!(stop_observed_during_drain.get());

            assert!(matches!(outcome, SupervisorOutcome::Exit(_)), "{outcome:?}");
            assert!(
                elapsed < Duration::from_secs(2),
                "stalled promotion drain waited a second stop budget ({elapsed:?})"
            );
            assert_pid_gone(obs_pid);
        }

        #[test]
        fn finish_unix_promotion_without_supervision_fences_stop_before_and_during_guard_drop() {
            struct SignalOnDrop(Arc<AtomicBool>);

            impl Drop for SignalOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }

            let temp = TempDir::new("auto-unix-exec-fence");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "77".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let role = WorkerLaunchRole::Observer("promoted test".to_string());
            let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
            let mut log = Log::stderr_only();

            let mut exec_called = false;
            let code_before = finish_unix_promotion_without_supervision(
                &ctx,
                &plan,
                &role,
                (),
                &mut log,
                || Some(libc::SIGTERM),
                |_| {
                    exec_called = true;
                    Ok(99)
                },
            )
            .unwrap();
            assert_eq!(code_before, EX_OK);
            assert!(!exec_called);
            assert!(!layout.state_file().exists());

            let stop_on_drop = Arc::new(AtomicBool::new(false));
            let guard = SignalOnDrop(Arc::clone(&stop_on_drop));
            let mut exec_after_drop = false;
            let code_during = finish_unix_promotion_without_supervision(
                &ctx,
                &plan,
                &role,
                guard,
                &mut log,
                || stop_on_drop.load(Ordering::SeqCst).then_some(libc::SIGTERM),
                |_| {
                    exec_after_drop = true;
                    Ok(99)
                },
            )
            .unwrap();
            assert_eq!(code_during, EX_OK);
            assert!(!exec_after_drop);

            let mut exec_normal = false;
            let code_normal = finish_unix_promotion_without_supervision(
                &ctx,
                &plan,
                &role,
                (),
                &mut log,
                || None,
                |_| {
                    exec_normal = true;
                    Ok(7)
                },
            )
            .unwrap();
            assert_eq!(code_normal, 7);
            assert!(exec_normal);
        }

        #[test]
        fn fatal_prep_spawn_cleanup_error_aborts_immediately_and_cleans_up_observer() {
            let temp = TempDir::new("auto-fatal-prep-spawn");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "88".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let obs_ready = temp.path().join("fatal-obs-ready");
            let obs_drained = temp.path().join("fatal-obs-drained");
            let obs_script = temp.path().join("fatal-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf cleaned > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    obs_drained.display(),
                    obs_ready.display()
                ),
            );
            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&obs_ready, Duration::from_secs(2));

            let attempts = Arc::new(AtomicU32::new(0));
            let seen = Arc::clone(&attempts);
            let mut log = Log::stderr_only();
            let err = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |_| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Err(PrepSpawnError::FatalCleanup(anyhow!(
                        "simulated fatal job cleanup during prep spawn"
                    )))
                },
                |_| unreachable!("fatal prep spawn must not succeed"),
            )
            .unwrap_err();
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            assert!(
                format!("{err:#}").contains("simulated fatal job cleanup during prep spawn"),
                "{err:#}"
            );
            assert_eq!(fs::read_to_string(&obs_drained).unwrap(), "cleaned");
            assert_pid_gone(obs_pid);
        }

        #[test]
        fn transient_prep_failures_recover_after_cooldown_and_promote_without_restart() {
            let temp = TempDir::new("auto-sup-cooldown-recover");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "91".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ready_file = temp.path().join("recover-obs-ready");
            let drained_file = temp.path().join("recover-obs-drained");
            let observer_script = temp.path().join("recover-obs.sh");
            write_exec(
                &observer_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf drained > \"{}\"; exit 0' TERM\nprintf '%s' \"$$\" > \"{}\"\nwhile true; do sleep 1; done\n",
                    drained_file.display(),
                    ready_file.display()
                ),
            );
            let unavail_prep = temp.path().join("unavail-prep.sh");
            write_exec(
                &unavail_prep,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_UNAVAILABLE),
            );
            let tempfail_prep = temp.path().join("tempfail-prep.sh");
            write_exec(
                &tempfail_prep,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_TEMPFAIL),
            );
            let ok_prep = temp.path().join("ok-prep.sh");
            write_exec(&ok_prep, "#!/bin/sh\nexit 0\n");

            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let expected_pin = pins.shard_worker.clone().unwrap();

            let observer_plan = fake_observer_plan(&layout, &observer_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&ready_file, Duration::from_secs(2));
            let initial_pid_text = fs::read_to_string(&ready_file).unwrap();

            let cooldown = Duration::from_millis(90);
            let spawn_history: Arc<std::sync::Mutex<Vec<(u32, Instant)>>> =
                Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen_history = Arc::clone(&spawn_history);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: cooldown,
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |attempt| {
                    seen_history.lock().unwrap().push((attempt, Instant::now()));
                    let script = match attempt {
                        1 | 3 => &unavail_prep,
                        2 | 4 => &tempfail_prep,
                        _ => &ok_prep,
                    };
                    let mut cmd = std::process::Command::new(script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            let history = spawn_history.lock().unwrap().clone();
            let attempts: Vec<u32> = history.iter().map(|(attempt, _)| *attempt).collect();
            assert_eq!(attempts, vec![1, 2, 3, 4, 5]);
            assert!(
                history[3].1.saturating_duration_since(history[2].1) >= cooldown,
                "attempt 4 must wait at least one cooldown after attempt 3: {history:?}"
            );
            assert_eq!(
                fs::read_to_string(&ready_file).unwrap(),
                initial_pid_text,
                "healthy observer must not restart before promotion"
            );
            assert_eq!(fs::read_to_string(&drained_file).unwrap(), "drained");
            assert_pid_gone(obs_pid);
            let state = BridgeState::read(&layout.state_file()).unwrap();
            assert!(
                state.compute.contains("will retry after cooldown"),
                "{}",
                state.compute
            );
            match outcome {
                SupervisorOutcome::Promote { role, .. } => assert!(role.is_community_shard()),
                other => panic!("expected Promote after cooldown recovery, got {other:?}"),
            }
        }

        #[test]
        fn stop_during_prep_cooldown_drains_observer_immediately_without_more_prep() {
            let temp = TempDir::new("auto-sup-stop-cooldown");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "92".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let obs_ready = temp.path().join("stop-cd-ready");
            let obs_drained = temp.path().join("stop-cd-drained");
            let obs_script = temp.path().join("stop-cd-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf cooldown-drained > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    obs_drained.display(),
                    obs_ready.display()
                ),
            );
            let tempfail_prep = temp.path().join("tempfail-prep.sh");
            write_exec(
                &tempfail_prep,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_TEMPFAIL),
            );

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&obs_ready, Duration::from_secs(2));

            let stop_flag = Arc::new(AtomicBool::new(false));
            let stop_at: Arc<std::sync::Mutex<Option<Instant>>> =
                Arc::new(std::sync::Mutex::new(None));
            let trigger_flag = Arc::clone(&stop_flag);
            let trigger_at = Arc::clone(&stop_at);
            let state_path = layout.state_file();
            let watcher = std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state.compute.contains("will retry after cooldown")
                    {
                        *trigger_at.lock().unwrap() = Some(Instant::now());
                        trigger_flag.store(true, Ordering::SeqCst);
                        return true;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                trigger_flag.store(true, Ordering::SeqCst);
                false
            });

            let attempts = Arc::new(AtomicU32::new(0));
            let seen_attempts = Arc::clone(&attempts);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || stop_flag.load(Ordering::SeqCst).then_some(libc::SIGTERM),
                |_| {
                    seen_attempts.fetch_add(1, Ordering::SeqCst);
                    let mut cmd = std::process::Command::new(&tempfail_prep);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("failing prep must not reach post-prep"),
            )
            .unwrap();

            assert!(watcher.join().unwrap(), "supervisor never entered cooldown");
            let stop_started = stop_at.lock().unwrap().expect("stop timestamp recorded");
            assert!(
                stop_started.elapsed() < Duration::from_secs(3),
                "stop during 60s cooldown took too long ({:?})",
                stop_started.elapsed()
            );
            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(attempts.load(Ordering::SeqCst), MAX_PREP_ATTEMPTS);
            assert_eq!(
                fs::read_to_string(&obs_drained).unwrap(),
                "cooldown-drained"
            );
            assert_pid_gone(obs_pid);
        }

        #[test]
        fn opt_out_and_admission_loss_during_cooldown_suppress_further_prep() {
            let temp = TempDir::new("auto-sup-optout-cooldown");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "93".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let unavail_prep = temp.path().join("unavail-prep.sh");
            write_exec(
                &unavail_prep,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_UNAVAILABLE),
            );
            let obs_ready = temp.path().join("optout-cd-obs-ready");
            let release_opt_out = temp.path().join("release-opt-out");
            let obs_script = temp.path().join("optout-cd-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\nprintf '%s' \"$$\" > \"{}\"\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 0\n",
                    obs_ready.display(),
                    release_opt_out.display()
                ),
            );

            let state_path = layout.state_file();
            let release_trigger = release_opt_out.clone();
            let watcher = std::thread::spawn(move || {
                let started = Instant::now();
                let mut saw_opt_out = false;
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state.compute == "off: the operator turned compute contribution off"
                    {
                        saw_opt_out = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(150));
                let _ = fs::write(&release_trigger, b"go");
                saw_opt_out
            });

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&obs_ready, Duration::from_secs(2));
            let initial_pid_text = fs::read_to_string(&obs_ready).unwrap();

            let opt_out_cooldown = Duration::from_millis(60);
            let attempts = Arc::new(AtomicU32::new(0));
            let seen_attempts = Arc::clone(&attempts);
            let opt_out_checks = Arc::new(AtomicU32::new(0));
            let seen_opt_out_checks = Arc::clone(&opt_out_checks);
            let saw_cooldown = Arc::new(AtomicBool::new(false));
            let saw_cooldown_for_check = Arc::clone(&saw_cooldown);
            let opt_out_spawns: Arc<std::sync::Mutex<Vec<Instant>>> =
                Arc::new(std::sync::Mutex::new(Vec::new()));
            let spawns_for_check = Arc::clone(&opt_out_spawns);
            let spawns_for_spawn = Arc::clone(&opt_out_spawns);
            let deadline = Instant::now() + Duration::from_secs(60);
            let timed_out = std::cell::Cell::new(false);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop_with_admission(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: opt_out_cooldown,
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || {
                    if Instant::now() >= deadline {
                        timed_out.set(true);
                        Some(libc::SIGTERM)
                    } else {
                        None
                    }
                },
                |log| {
                    let check = seen_opt_out_checks.fetch_add(1, Ordering::SeqCst) + 1;
                    if check == MAX_PREP_ATTEMPTS + 1 {
                        let cooldown_state = BridgeState::read(&layout.state_file()).unwrap();
                        assert!(
                            cooldown_state.compute.contains("will retry after cooldown"),
                            "{}",
                            cooldown_state.compute
                        );
                        let third_spawn = spawns_for_check.lock().unwrap()[2];
                        assert!(
                            third_spawn.elapsed() >= opt_out_cooldown,
                            "cooldown retry admission check fired before cooldown elapsed"
                        );
                        saw_cooldown_for_check.store(true, Ordering::SeqCst);
                        consent::write_consent(&layout, false).unwrap();
                    }
                    check_prep_admission_with(&ctx, log, || Ok(8 * shard_policy::GIB))
                },
                |_| {
                    seen_attempts.fetch_add(1, Ordering::SeqCst);
                    spawns_for_spawn.lock().unwrap().push(Instant::now());
                    let mut cmd = std::process::Command::new(&unavail_prep);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("opt-out during cooldown must suppress promotion"),
            )
            .unwrap();
            assert!(!timed_out.get(), "opt-out cooldown test exceeded deadline");
            let saw_opt_out = watcher.join().unwrap();
            assert!(
                saw_cooldown.load(Ordering::SeqCst),
                "supervisor never entered cooldown before opt-out"
            );
            assert!(
                saw_opt_out,
                "supervisor never observed opt-out at cooldown retry boundary"
            );
            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_eq!(attempts.load(Ordering::SeqCst), MAX_PREP_ATTEMPTS);
            assert_eq!(opt_out_checks.load(Ordering::SeqCst), MAX_PREP_ATTEMPTS + 1);
            assert_eq!(
                fs::read_to_string(&obs_ready).unwrap(),
                initial_pid_text,
                "observer must remain the same process across cooldown opt-out"
            );
            assert_pid_gone(obs_pid);
            let state1 = BridgeState::read(&layout.state_file()).unwrap();
            assert_eq!(
                state1.compute,
                "off: the operator turned compute contribution off"
            );

            let _ = fs::remove_file(layout.consent_file());
            let _ = fs::remove_file(layout.state_file());
            let _ = fs::remove_file(&release_opt_out);
            let _ = fs::remove_file(&obs_ready);
            let state_path2 = layout.state_file();
            let watcher2 = std::thread::spawn(move || {
                let started = Instant::now();
                let mut saw_memory_stop = false;
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path2)
                        && state.compute.contains("host memory did not qualify")
                    {
                        saw_memory_stop = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(150));
                let _ = fs::write(&release_opt_out, b"go");
                saw_memory_stop
            });

            let mut observer2 = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid2 = observer2.id() as libc::pid_t;
            wait_for_file(&obs_ready, Duration::from_secs(2));
            let initial_pid_text2 = fs::read_to_string(&obs_ready).unwrap();

            let attempts2 = Arc::new(AtomicU32::new(0));
            let seen_attempts2 = Arc::clone(&attempts2);
            let admission_checks = Arc::new(AtomicU32::new(0));
            let seen_checks = Arc::clone(&admission_checks);
            let deadline2 = Instant::now() + Duration::from_secs(60);
            let timed_out2 = std::cell::Cell::new(false);
            let outcome2 = supervise_loop_with_admission(
                &ctx,
                &observer_plan,
                &mut observer2,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_millis(50),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || {
                    if Instant::now() >= deadline2 {
                        timed_out2.set(true);
                        Some(libc::SIGTERM)
                    } else {
                        None
                    }
                },
                |log| {
                    let check = seen_checks.fetch_add(1, Ordering::SeqCst) + 1;
                    if check == MAX_PREP_ATTEMPTS + 1 {
                        let cooldown_state = BridgeState::read(&layout.state_file()).unwrap();
                        assert!(
                            cooldown_state.compute.contains("will retry after cooldown"),
                            "{}",
                            cooldown_state.compute
                        );
                    }
                    check_prep_admission_with(&ctx, log, || {
                        if check <= MAX_PREP_ATTEMPTS {
                            Ok(8 * shard_policy::GIB)
                        } else {
                            Err(MemoryProbeError::Unavailable(
                                "nominal RAM 8 GB is below the 16 GB shard worker requirement"
                                    .to_string(),
                            ))
                        }
                    })
                },
                |_| {
                    seen_attempts2.fetch_add(1, Ordering::SeqCst);
                    let mut cmd = std::process::Command::new(&unavail_prep);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("ineligible host must stay observer without promoting"),
            )
            .unwrap();
            assert!(
                !timed_out2.get(),
                "admission-loss cooldown test exceeded deadline"
            );
            assert!(
                watcher2.join().unwrap(),
                "supervisor never recorded memory disqualification at cooldown retry boundary"
            );
            assert_eq!(outcome2, SupervisorOutcome::Exit(0));
            assert_eq!(attempts2.load(Ordering::SeqCst), MAX_PREP_ATTEMPTS);
            assert_eq!(
                admission_checks.load(Ordering::SeqCst),
                MAX_PREP_ATTEMPTS + 1
            );
            assert_eq!(
                fs::read_to_string(&obs_ready).unwrap(),
                initial_pid_text2,
                "observer must remain the same process after cooldown admission loss"
            );
            assert_pid_gone(obs_pid2);
            let state2 = BridgeState::read(&layout.state_file()).unwrap();
            assert!(
                state2.compute.starts_with("off: ")
                    && state2.compute.contains("host memory did not qualify"),
                "{}",
                state2.compute
            );
        }

        #[test]
        fn terminal_prep_failures_fail_closed_without_retrying() {
            let temp = TempDir::new("auto-sup-terminal-fail");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "94".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };

            let cases = [
                (
                    "ex_config",
                    format!("#!/bin/sh\nexit {}\n", exit::EX_CONFIG),
                ),
                ("ex_usage", format!("#!/bin/sh\nexit {}\n", exit::EX_USAGE)),
                (
                    "ex_software",
                    format!("#!/bin/sh\nexit {}\n", exit::EX_SOFTWARE),
                ),
                ("unknown_1", "#!/bin/sh\nexit 1\n".to_string()),
                ("signal_kill", "#!/bin/sh\nkill -KILL $$\n".to_string()),
            ];

            for (label, script_body) in cases {
                let _ = fs::remove_file(layout.state_file());
                let prep_script = temp.path().join(format!("term-{label}.sh"));
                write_exec(&prep_script, &script_body);
                let release_file = temp.path().join(format!("release-{label}"));
                let obs_script = temp.path().join(format!("obs-{label}.sh"));
                write_exec(
                    &obs_script,
                    &format!(
                        "#!/bin/sh\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 0\n",
                        release_file.display()
                    ),
                );
                let state_path = layout.state_file();
                let watcher = std::thread::spawn(move || {
                    let started = Instant::now();
                    let mut saw_stop = false;
                    while started.elapsed() < Duration::from_secs(5) {
                        if let Ok(state) = BridgeState::read(&state_path)
                            && state.compute.contains("stopped after permanent failure")
                        {
                            saw_stop = true;
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    std::thread::sleep(Duration::from_millis(120));
                    let _ = fs::write(&release_file, b"go");
                    saw_stop
                });

                let observer_plan = fake_observer_plan(&layout, &obs_script);
                let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
                let attempts = Arc::new(AtomicU32::new(0));
                let seen_attempts = Arc::clone(&attempts);
                let mut log = Log::stderr_only();
                let outcome = supervise_loop(
                    &ctx,
                    &observer_plan,
                    &mut observer,
                    SuperviseTiming {
                        retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                        retry_cooldown: Duration::from_millis(40),
                        poll_interval: Duration::from_millis(10),
                        drain_timeout: Duration::from_secs(2),
                        stop_drain_timeout: Duration::from_secs(2),
                    },
                    &mut log,
                    || None,
                    |_| {
                        seen_attempts.fetch_add(1, Ordering::SeqCst);
                        let mut cmd = std::process::Command::new(&prep_script);
                        OwnedPrepChild::spawn_command(&mut cmd)
                    },
                    |_| unreachable!("{label}: terminal failure must never reach post-prep"),
                )
                .unwrap();

                assert!(
                    watcher.join().unwrap(),
                    "{label}: terminal stop state missing"
                );
                assert_eq!(outcome, SupervisorOutcome::Exit(0), "{label}");
                assert_eq!(
                    attempts.load(Ordering::SeqCst),
                    1,
                    "{label}: terminal prep failure must not retry"
                );
                let state = BridgeState::read(&layout.state_file()).unwrap();
                assert!(
                    state.compute.starts_with("off: ")
                        && state.compute.contains("stopped after permanent failure"),
                    "{label}: {}",
                    state.compute
                );
            }

            let _ = fs::remove_file(layout.state_file());
            let tempfail_script = temp.path().join("mixed-tempfail.sh");
            write_exec(
                &tempfail_script,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_TEMPFAIL),
            );
            let config_script = temp.path().join("mixed-config.sh");
            write_exec(
                &config_script,
                &format!("#!/bin/sh\nexit {}\n", exit::EX_CONFIG),
            );
            let release_mixed = temp.path().join("release-mixed");
            let obs_mixed = temp.path().join("obs-mixed.sh");
            write_exec(
                &obs_mixed,
                &format!(
                    "#!/bin/sh\nwhile [ ! -f \"{}\" ]; do sleep 0.02; done\nexit 0\n",
                    release_mixed.display()
                ),
            );
            let state_path = layout.state_file();
            let watcher_mixed = std::thread::spawn(move || {
                let started = Instant::now();
                let mut saw_stop = false;
                while started.elapsed() < Duration::from_secs(5) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state.compute.contains("stopped after permanent failure")
                    {
                        saw_stop = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                std::thread::sleep(Duration::from_millis(120));
                let _ = fs::write(&release_mixed, b"go");
                saw_stop
            });
            let observer_plan = fake_observer_plan(&layout, &obs_mixed);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let mixed_attempts = Arc::new(AtomicU32::new(0));
            let seen_mixed = Arc::clone(&mixed_attempts);
            let mut log = Log::stderr_only();
            let outcome_mixed = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_millis(40),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(2),
                    stop_drain_timeout: Duration::from_secs(2),
                },
                &mut log,
                || None,
                |attempt| {
                    seen_mixed.fetch_add(1, Ordering::SeqCst);
                    let script = if attempt == 1 {
                        &tempfail_script
                    } else {
                        &config_script
                    };
                    let mut cmd = std::process::Command::new(script);
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| unreachable!("mixed terminal failure must not reach post-prep"),
            )
            .unwrap();
            assert!(watcher_mixed.join().unwrap());
            assert_eq!(outcome_mixed, SupervisorOutcome::Exit(0));
            assert_eq!(mixed_attempts.load(Ordering::SeqCst), 2);
        }

        #[test]
        fn slow_prep_children_never_overlap_across_burst_and_cooldown_retries() {
            let temp = TempDir::new("auto-sup-no-overlap");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Headless, &body);
            let address = "95".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let obs_ready = temp.path().join("no-overlap-obs-ready");
            let obs_drained = temp.path().join("no-overlap-obs-drained");
            let obs_script = temp.path().join("no-overlap-obs.sh");
            write_exec(
                &obs_script,
                &format!(
                    "#!/bin/sh\ntrap 'printf drained > \"{}\"; exit 0' TERM\nprintf ready > \"{}\"\nwhile true; do sleep 1; done\n",
                    obs_drained.display(),
                    obs_ready.display()
                ),
            );
            let active_lock_dir = temp.path().join("active-prep.lockdir");
            let overlap_marker = temp.path().join("overlap-detected");
            let prep_script = temp.path().join("slow-serialized-prep.sh");
            write_exec(
                &prep_script,
                &format!(
                    "#!/bin/sh\nif ! mkdir \"{}\" 2>/dev/null; then\n  printf overlap > \"{}\"\n  exit {}\nfi\nsleep 0.12\nrmdir \"{}\"\nexit \"$1\"\n",
                    active_lock_dir.display(),
                    overlap_marker.display(),
                    exit::EX_CONFIG,
                    active_lock_dir.display()
                ),
            );

            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let expected_pin = pins.shard_worker.clone().unwrap();

            let observer_plan = fake_observer_plan(&layout, &obs_script);
            let mut observer = OwnedObserverChild::spawn(&observer_plan).unwrap();
            let obs_pid = observer.id() as libc::pid_t;
            wait_for_file(&obs_ready, Duration::from_secs(2));

            let attempts = Arc::new(AtomicU32::new(0));
            let seen_attempts = Arc::clone(&attempts);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(10), Duration::from_millis(10)],
                    retry_cooldown: Duration::from_millis(30),
                    poll_interval: Duration::from_millis(10),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |attempt| {
                    seen_attempts.fetch_add(1, Ordering::SeqCst);
                    let code = match attempt {
                        1 | 3 => exit::EX_UNAVAILABLE,
                        2 | 4 => exit::EX_TEMPFAIL,
                        _ => exit::EX_OK,
                    };
                    let mut cmd = std::process::Command::new(&prep_script);
                    cmd.arg(code.to_string());
                    OwnedPrepChild::spawn_command(&mut cmd)
                },
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            assert!(
                !overlap_marker.exists(),
                "supervisor spawned overlapping model preparation children"
            );
            assert!(
                !active_lock_dir.exists(),
                "last prep child must have exited cleanly before promotion"
            );
            assert_eq!(attempts.load(Ordering::SeqCst), 5);
            assert_eq!(fs::read_to_string(&obs_drained).unwrap(), "drained");
            assert_pid_gone(obs_pid);
            assert!(matches!(outcome, SupervisorOutcome::Promote { .. }));
        }
    }

    #[cfg(windows)]
    mod windows_supervisor_tests {
        use super::*;
        use arc_crypto::secret_file::{
            DESKTOP_SHUTDOWN_ACK_FILE_NAME, DESKTOP_SHUTDOWN_CONTROL_DIR_NAME,
            acknowledge_desktop_shutdown_receipt, durably_publish_new_private,
        };
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        const WIN_ACK_HELPER_TEST: &str =
            "auto_activate::tests::windows_supervisor_tests::windows_mock_ack_helper";

        fn powershell_executable() -> PathBuf {
            let root = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            root.join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        }

        fn cmd_executable() -> PathBuf {
            let root = std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
            root.join("System32").join("cmd.exe")
        }

        fn ps_quote(value: &str) -> String {
            format!("'{}'", value.replace('\'', "''"))
        }

        fn wait_for_file(path: &Path, timeout: Duration) {
            let started = Instant::now();
            while !path.exists() {
                assert!(
                    started.elapsed() < timeout,
                    "timed out waiting for {}",
                    path.display()
                );
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        fn assert_windows_pid_exited(pid: u32) {
            use windows_sys::Win32::Foundation::{
                CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0,
            };
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
            };

            assert!(pid > 0);
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                assert_eq!(
                    error.raw_os_error(),
                    Some(ERROR_INVALID_PARAMETER as i32),
                    "OpenProcess failed unexpectedly for pid {pid}: {error}"
                );
                return;
            }
            let waited = unsafe { WaitForSingleObject(handle, 4_000) };
            unsafe {
                CloseHandle(handle);
            }
            assert_eq!(
                waited, WAIT_OBJECT_0,
                "Windows child pid {pid} remained alive after teardown"
            );
        }

        fn write_mock_observer_ps1(
            script_path: &Path,
            mode: &str,
            ready_file: &Path,
            data_dir: &Path,
            executable: &Path,
            genesis: &Path,
            release_file: Option<&Path>,
        ) {
            let test_exe = std::env::current_exe().unwrap();
            let release_literal = release_file
                .map(|path| ps_quote(&path.to_string_lossy()))
                .unwrap_or_else(|| "''".to_string());
            let script = format!(
                "$ErrorActionPreference = 'Stop'\r\n\
$tokenFile = $null\r\n\
$lifecycleNonce = $null\r\n\
for ($i = 0; $i -lt $args.Length; $i++) {{\r\n\
  if ($args[$i] -eq '--desktop-shutdown-token-file' -and ($i + 1) -lt $args.Length) {{\r\n\
    $tokenFile = $args[$i + 1]\r\n\
  }}\r\n\
  if ($args[$i] -eq '--desktop-lifecycle-nonce' -and ($i + 1) -lt $args.Length) {{\r\n\
    $lifecycleNonce = $args[$i + 1]\r\n\
  }}\r\n\
}}\r\n\
if (-not $tokenFile -or -not (Test-Path -LiteralPath $tokenFile)) {{ exit 91 }}\r\n\
if (-not $lifecycleNonce -or $lifecycleNonce.Length -ne 64) {{ exit 90 }}\r\n\
$token = (Get-Content -Raw -LiteralPath $tokenFile).Trim()\r\n\
$requestFile = [System.IO.Path]::Combine([System.IO.Path]::GetDirectoryName($tokenFile), 'request')\r\n\
Set-Content -LiteralPath {ready} -Value $PID -NoNewline\r\n\
$mode = {mode}\r\n\
if ($mode -eq 'ignore_shutdown') {{\r\n\
  $releaseFile = {release_literal}\r\n\
  while (-not (Test-Path -LiteralPath $releaseFile)) {{ Start-Sleep -Milliseconds 25 }}\r\n\
  exit 0\r\n\
}}\r\n\
if ($mode -eq 'sleep_forever') {{\r\n\
  Start-Sleep -Seconds 30\r\n\
  exit 0\r\n\
}}\r\n\
$deadline = [DateTime]::UtcNow.AddSeconds(15)\r\n\
while (-not (Test-Path -LiteralPath $requestFile)) {{\r\n\
  if ([DateTime]::UtcNow -gt $deadline) {{ exit 92 }}\r\n\
  Start-Sleep -Milliseconds 20\r\n\
}}\r\n\
$lines = Get-Content -LiteralPath $requestFile\r\n\
if ($lines.Length -lt 4) {{ exit 93 }}\r\n\
$reqPid = ($lines[1] -replace '^pid=', '').Trim()\r\n\
$reqToken = ($lines[2] -replace '^token=', '').Trim()\r\n\
$reqNonce = ($lines[3] -replace '^nonce=', '').Trim()\r\n\
if ($reqPid -ne \"$PID\") {{ exit 94 }}\r\n\
if ($reqToken -ne $token) {{ exit 95 }}\r\n\
Remove-Item -LiteralPath $requestFile -Force\r\n\
if ($mode -eq 'missing_ack') {{ exit 0 }}\r\n\
$env:ARC_BRIDGE_WIN_ACK_MODE = $mode\r\n\
$env:ARC_BRIDGE_WIN_ACK_DATA_DIR = {data_dir}\r\n\
$env:ARC_BRIDGE_WIN_ACK_TOKEN = $reqToken\r\n\
$env:ARC_BRIDGE_WIN_ACK_NONCE = $reqNonce\r\n\
$env:ARC_BRIDGE_WIN_ACK_EXEC = {executable}\r\n\
$env:ARC_BRIDGE_WIN_ACK_GENESIS = {genesis}\r\n\
& {test_exe} --exact {helper} --nocapture | Out-Null\r\n\
if ($LASTEXITCODE -ne 0) {{ exit 96 }}\r\n\
if ($mode -eq 'nonzero_exit') {{ exit 7 }}\r\n\
exit 0\r\n",
                ready = ps_quote(&ready_file.to_string_lossy()),
                mode = ps_quote(mode),
                release_literal = release_literal,
                data_dir = ps_quote(&data_dir.to_string_lossy()),
                executable = ps_quote(&executable.to_string_lossy()),
                genesis = ps_quote(&genesis.to_string_lossy()),
                test_exe = ps_quote(&test_exe.to_string_lossy()),
                helper = WIN_ACK_HELPER_TEST,
            );
            fs::write(script_path, script.as_bytes()).unwrap();
        }

        fn mock_windows_observer_plan(layout: &Layout, ps1_script: &Path) -> LaunchPlan {
            LaunchPlan {
                program: powershell_executable(),
                args: vec![
                    OsString::from("-NoProfile"),
                    OsString::from("-ExecutionPolicy"),
                    OsString::from("Bypass"),
                    OsString::from("-File"),
                    ps1_script.as_os_str().to_os_string(),
                ],
                cwd: layout.node_dir.clone(),
                home: layout.node_home(),
                community: true,
                shard_worker: false,
                compute_model: None,
                observer_no_model_autodiscovery: false,
            }
        }

        fn spawn_quick_ok_prep() -> std::result::Result<OwnedPrepChild, PrepSpawnError> {
            spawn_exit_code_prep(exit::EX_OK)
        }

        fn spawn_exit_code_prep(code: i32) -> std::result::Result<OwnedPrepChild, PrepSpawnError> {
            let code_arg = code.to_string();
            let mut cmd = std::process::Command::new(cmd_executable());
            cmd.args(["/C", "exit", code_arg.as_str()]);
            OwnedPrepChild::spawn_command(&mut cmd)
        }

        fn spawn_slow_prep() -> std::result::Result<OwnedPrepChild, PrepSpawnError> {
            let mut cmd = std::process::Command::new(powershell_executable());
            cmd.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"]);
            OwnedPrepChild::spawn_command(&mut cmd)
        }

        #[test]
        fn windows_mock_ack_helper() {
            let Ok(mode) = std::env::var("ARC_BRIDGE_WIN_ACK_MODE") else {
                return;
            };
            let data_dir = PathBuf::from(std::env::var_os("ARC_BRIDGE_WIN_ACK_DATA_DIR").unwrap());
            let token_hex = std::env::var("ARC_BRIDGE_WIN_ACK_TOKEN").unwrap();
            let nonce_hex = std::env::var("ARC_BRIDGE_WIN_ACK_NONCE").unwrap();
            let executable = PathBuf::from(std::env::var_os("ARC_BRIDGE_WIN_ACK_EXEC").unwrap());
            let genesis = PathBuf::from(std::env::var_os("ARC_BRIDGE_WIN_ACK_GENESIS").unwrap());
            let token: [u8; 32] = hex::decode(token_hex).unwrap().try_into().unwrap();
            let nonce: [u8; 32] = hex::decode(nonce_hex).unwrap().try_into().unwrap();
            match mode.as_str() {
                "clean_ack" | "nonzero_exit" => {
                    acknowledge_desktop_shutdown_receipt(
                        &data_dir,
                        &token,
                        &nonce,
                        &executable,
                        &genesis,
                    )
                    .unwrap();
                }
                "wrong_ack" => {
                    let ack_path = data_dir
                        .canonicalize()
                        .unwrap()
                        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
                        .join(DESKTOP_SHUTDOWN_ACK_FILE_NAME);
                    let forged = format!(
                        "arc.desktop.shutdown-clean-ack.v1\nnonce={}\nforged=1\n",
                        hex::encode([0x55u8; 32])
                    );
                    durably_publish_new_private(&ack_path, forged.as_bytes()).unwrap();
                }
                other => panic!("unexpected windows mock ack mode {other}"),
            }
        }

        #[test]
        fn windows_owned_observer_authenticated_clean_ack_promotes_and_launches_worker() {
            let temp = TempDir::new("win-sup-promote");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Desktop, &body);
            let address = "ab".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ps_exe = powershell_executable();
            let ready_file = temp.path().join("win-obs-ready");
            let observer_ps1 = temp.path().join("mock-observer-clean.ps1");
            let shutdown_control = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            write_mock_observer_ps1(
                &observer_ps1,
                "clean_ack",
                &ready_file,
                shutdown_control.data_dir(),
                &ps_exe,
                &release.genesis,
                None,
            );
            let observer_plan = mock_windows_observer_plan(&layout, &observer_ps1);
            let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
                &observer_plan,
                shutdown_control,
                &ps_exe,
                &release.genesis,
                Some(pins.node_release.tag.as_str()),
            )
            .unwrap();
            let observer_pid = observer.id();
            wait_for_file(&ready_file, Duration::from_secs(10));
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );

            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let expected_pin = pins.shard_worker.clone().unwrap();
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(20),
                    drain_timeout: Duration::from_secs(15),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| spawn_quick_ok_prep(),
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            assert_windows_pid_exited(observer_pid);
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Clear,
                "authenticated clean shutdown ACK and receipt must be durably consumed before worker launch"
            );

            match outcome {
                SupervisorOutcome::Promote { plan, role } => {
                    assert!(role.is_community_shard());
                    let args: Vec<String> = plan
                        .args
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect();
                    assert!(args.contains(&"--community-shard-worker".to_string()));
                    assert!(args.contains(&"--threads".to_string()));
                    assert!(args.contains(&"1".to_string()));
                    assert!(!args.contains(&"--desktop-shutdown-token-file".to_string()));

                    let promoted_marker = temp.path().join("promoted-worker-ran.txt");
                    let worker_ps1 = temp.path().join("mock-promoted-worker.ps1");
                    fs::write(
                        &worker_ps1,
                        format!(
                            "Set-Content -LiteralPath {} -Value ($args -join ' ') -NoNewline\r\nexit 0\r\n",
                            ps_quote(&promoted_marker.to_string_lossy())
                        ),
                    )
                    .unwrap();
                    let mut runnable_worker_plan = LaunchPlan {
                        program: ps_exe,
                        args: vec![
                            OsString::from("-NoProfile"),
                            OsString::from("-ExecutionPolicy"),
                            OsString::from("Bypass"),
                            OsString::from("-File"),
                            worker_ps1.into_os_string(),
                        ],
                        cwd: plan.cwd,
                        home: plan.home,
                        community: plan.community,
                        shard_worker: plan.shard_worker,
                        compute_model: plan.compute_model,
                        observer_no_model_autodiscovery: plan.observer_no_model_autodiscovery,
                    };
                    runnable_worker_plan.args.extend(plan.args);
                    drop(observer);
                    let worker_exit = launch::exec(&runnable_worker_plan).unwrap();
                    assert_eq!(worker_exit, 0);
                    let worker_args = fs::read_to_string(&promoted_marker).unwrap();
                    assert!(
                        worker_args.contains("--community-shard-worker"),
                        "{worker_args}"
                    );
                    assert!(worker_args.contains("--threads 1"), "{worker_args}");
                }
                other => panic!("expected Promote, got {other:?}"),
            }
        }

        #[test]
        fn windows_missing_wrong_ack_and_nonzero_exit_refuse_promotion_preserving_receipt() {
            let ps_exe = powershell_executable();
            for (mode, expected_state) in [
                ("missing_ack", DesktopShutdownLifecycleState::Armed),
                ("wrong_ack", DesktopShutdownLifecycleState::ArmedAndAcked),
                ("nonzero_exit", DesktopShutdownLifecycleState::ArmedAndAcked),
            ] {
                let temp = TempDir::new(&format!("win-sup-refuse-{mode}"));
                let body = tiny_model_bytes();
                let (layout, invocation, pins, release, archived) =
                    test_fixture(&temp, LegacyKind::Desktop, &body);
                let address = "cd".repeat(32);
                let ctx = ActivationContext {
                    layout: &layout,
                    invocation: &invocation,
                    pins: &pins,
                    release: &release,
                    archived: &archived,
                    address: &address,
                };
                let ready_file = temp.path().join("ready");
                let observer_ps1 = temp.path().join(format!("mock-{mode}.ps1"));
                let shutdown_control = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
                write_mock_observer_ps1(
                    &observer_ps1,
                    mode,
                    &ready_file,
                    shutdown_control.data_dir(),
                    &ps_exe,
                    &release.genesis,
                    None,
                );
                let observer_plan = mock_windows_observer_plan(&layout, &observer_ps1);
                let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
                    &observer_plan,
                    shutdown_control,
                    &ps_exe,
                    &release.genesis,
                    Some(pins.node_release.tag.as_str()),
                )
                .unwrap();
                let observer_pid = observer.id();
                wait_for_file(&ready_file, Duration::from_secs(10));

                let model_path = layout.model_destination(&pins.model.file_name);
                layout::ensure_private_dir(&layout.models_dir()).unwrap();
                fs::write(&model_path, &body).unwrap();
                let expected_pin = pins.shard_worker.clone().unwrap();
                let mut log = Log::stderr_only();
                let err = supervise_loop(
                    &ctx,
                    &observer_plan,
                    &mut observer,
                    SuperviseTiming {
                        retry_backoffs: &[Duration::from_millis(20)],
                        retry_cooldown: Duration::from_secs(60),
                        poll_interval: Duration::from_millis(20),
                        drain_timeout: Duration::from_secs(15),
                        stop_drain_timeout: Duration::from_secs(5),
                    },
                    &mut log,
                    || None,
                    |_| spawn_quick_ok_prep(),
                    |_| {
                        let role = WorkerLaunchRole::CommunityShardWorker {
                            model: model_path.clone(),
                            pin: Box::new(expected_pin.clone()),
                            max_working_set_bytes: 8 * shard_policy::GIB,
                            admitted_max_resident_layers: 6,
                        };
                        let plan =
                            launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                        Ok(PostPrepResolution::Ready { plan, role })
                    },
                )
                .unwrap_err();
                assert_windows_pid_exited(observer_pid);
                assert!(format!("{err:#}").contains("refusing"), "{mode}: {err:#}");
                assert_eq!(
                    desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                    expected_state,
                    "{mode}: pending shutdown receipt must be preserved on refusal"
                );
            }
        }

        #[test]
        fn windows_callback_error_and_stop_failure_preserve_errors_and_leave_no_orphans() {
            let ps_exe = powershell_executable();

            let temp_cb = TempDir::new("win-sup-cb-err");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp_cb, LegacyKind::Desktop, &body);
            let address = "ef".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let cb_ready = temp_cb.path().join("cb-ready");
            let cb_ps1 = temp_cb.path().join("cb-sleep.ps1");
            let shutdown_control = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            write_mock_observer_ps1(
                &cb_ps1,
                "sleep_forever",
                &cb_ready,
                shutdown_control.data_dir(),
                &ps_exe,
                &release.genesis,
                None,
            );
            let observer_plan = mock_windows_observer_plan(&layout, &cb_ps1);
            let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
                &observer_plan,
                shutdown_control,
                &ps_exe,
                &release.genesis,
                Some(pins.node_release.tag.as_str()),
            )
            .unwrap();
            let cb_pid = observer.id();
            wait_for_file(&cb_ready, Duration::from_secs(10));
            let mut log = Log::stderr_only();
            let cb_err = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(20),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| spawn_quick_ok_prep(),
                |_| Err(anyhow!("simulated windows callback error")),
            )
            .unwrap_err();
            assert!(
                format!("{cb_err:#}").contains("simulated windows callback error"),
                "{cb_err:#}"
            );
            assert_windows_pid_exited(cb_pid);
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );

            let temp_stop = TempDir::new("win-sup-stop-err");
            let (layout_s, invocation_s, pins_s, release_s, archived_s) =
                test_fixture(&temp_stop, LegacyKind::Desktop, &body);
            let ctx_s = ActivationContext {
                layout: &layout_s,
                invocation: &invocation_s,
                pins: &pins_s,
                release: &release_s,
                archived: &archived_s,
                address: &address,
            };
            let stop_ready = temp_stop.path().join("stop-ready");
            let stop_ps1 = temp_stop.path().join("stop-sleep.ps1");
            let stop_ctl = DesktopShutdownControl::prepare(&layout_s.data_dir()).unwrap();
            write_mock_observer_ps1(
                &stop_ps1,
                "sleep_forever",
                &stop_ready,
                stop_ctl.data_dir(),
                &ps_exe,
                &release_s.genesis,
                None,
            );
            let stop_plan = mock_windows_observer_plan(&layout_s, &stop_ps1);
            let obs_pid_s: u32;
            let prep_pid_slot = Arc::new(std::sync::atomic::AtomicU32::new(0));
            {
                let mut obs_s = OwnedObserverChild::spawn_with_shutdown_control(
                    &stop_plan,
                    stop_ctl,
                    &ps_exe,
                    &release_s.genesis,
                    Some(pins_s.node_release.tag.as_str()),
                )
                .unwrap();
                obs_pid_s = obs_s.id();
                obs_s.set_inject_stop_error("simulated windows stop teardown error");
                wait_for_file(&stop_ready, Duration::from_secs(10));

                let stop_flag = Arc::new(AtomicBool::new(false));
                let trigger_stop = Arc::clone(&stop_flag);
                let prep_pid_reader = Arc::clone(&prep_pid_slot);
                std::thread::spawn(move || {
                    let started = Instant::now();
                    while prep_pid_reader.load(Ordering::SeqCst) == 0
                        && started.elapsed() < Duration::from_secs(5)
                    {
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    trigger_stop.store(true, Ordering::SeqCst);
                });

                let prep_pid_writer = Arc::clone(&prep_pid_slot);
                let stop_err = supervise_loop(
                    &ctx_s,
                    &stop_plan,
                    &mut obs_s,
                    SuperviseTiming {
                        retry_backoffs: &[Duration::from_millis(20)],
                        retry_cooldown: Duration::from_secs(60),
                        poll_interval: Duration::from_millis(20),
                        drain_timeout: Duration::from_secs(5),
                        stop_drain_timeout: Duration::from_secs(5),
                    },
                    &mut log,
                    || stop_flag.load(Ordering::SeqCst).then_some(15),
                    |_| {
                        let mut child = spawn_slow_prep()?;
                        prep_pid_writer.store(child.id(), Ordering::SeqCst);
                        child.set_inject_cancel_error("simulated windows prep cancel error");
                        Ok(child)
                    },
                    |_| unreachable!("stop must cancel prep"),
                )
                .unwrap_err();
                let rendered = format!("{stop_err:#}");
                assert!(
                    rendered.contains("simulated windows prep cancel error"),
                    "{rendered}"
                );
                assert!(
                    rendered.contains("simulated windows stop teardown error"),
                    "{rendered}"
                );
            }
            assert_windows_pid_exited(obs_pid_s);
            let spawned_prep_pid = prep_pid_slot.load(Ordering::SeqCst);
            assert!(spawned_prep_pid > 0);
            assert_windows_pid_exited(spawned_prep_pid);
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout_s.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );
        }

        #[test]
        fn windows_observer_that_ignores_shutdown_request_is_never_force_killed_to_promote() {
            let temp = TempDir::new("win-sup-no-force-promote");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Desktop, &body);
            let address = "9a".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ps_exe = powershell_executable();
            let ready_file = temp.path().join("stubborn-win-ready");
            let release_file = temp.path().join("stubborn-win-release");
            let observer_ps1 = temp.path().join("mock-stubborn.ps1");
            let shutdown_control = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            let request_file = shutdown_control.request_file().to_path_buf();
            write_mock_observer_ps1(
                &observer_ps1,
                "ignore_shutdown",
                &ready_file,
                shutdown_control.data_dir(),
                &ps_exe,
                &release.genesis,
                Some(&release_file),
            );
            let observer_plan = mock_windows_observer_plan(&layout, &observer_ps1);
            let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
                &observer_plan,
                shutdown_control,
                &ps_exe,
                &release.genesis,
                Some(pins.node_release.tag.as_str()),
            )
            .unwrap();
            let observer_pid = observer.id();
            wait_for_file(&ready_file, Duration::from_secs(10));

            let release_trigger = release_file.clone();
            let state_path = layout.state_file();
            let request_seen_removed = Arc::new(AtomicBool::new(false));
            let request_removed_flag = Arc::clone(&request_seen_removed);
            let request_watch = request_file.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                while started.elapsed() < Duration::from_secs(10) {
                    if let Ok(state) = BridgeState::read(&state_path)
                        && state
                            .compute
                            .contains("did not drain cleanly for promotion")
                    {
                        request_removed_flag.store(!request_watch.exists(), Ordering::SeqCst);
                        let _ = fs::write(&release_trigger, b"go");
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                let _ = fs::write(&release_trigger, b"timeout");
            });

            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let expected_pin = pins.shard_worker.clone().unwrap();
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(20),
                    drain_timeout: Duration::from_millis(200),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| spawn_quick_ok_prep(),
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            assert_eq!(outcome, SupervisorOutcome::Exit(0));
            assert_windows_pid_exited(observer_pid);
            assert_eq!(
                fs::read_to_string(&release_file).unwrap(),
                "go",
                "observer must remain alive without force termination until released cleanly"
            );
            assert!(
                request_seen_removed.load(Ordering::SeqCst),
                "unconsumed shutdown request must be removed immediately upon promotion drain timeout"
            );
            assert!(!request_file.exists());
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed,
                "pending shutdown receipt must remain armed when promotion timed out"
            );
        }

        #[test]
        fn windows_prep_spawn_cleanup_failure_maps_to_fatal_and_aborts_supervise_loop() {
            let mapped_spawn =
                OwnedPrepChild::map_job_spawn_error(launch::windows_job::JobSpawnError::Spawn(
                    io::Error::new(io::ErrorKind::NotFound, "missing exe"),
                ));
            assert!(matches!(mapped_spawn, PrepSpawnError::Retryable(_)));

            let mapped_cleanup = OwnedPrepChild::map_job_spawn_error(
                launch::windows_job::JobSpawnError::CleanupFailed {
                    cause: io::Error::other("assign failed"),
                    cleanup: io::Error::new(io::ErrorKind::TimedOut, "job reap timed out"),
                },
            );
            match mapped_cleanup {
                PrepSpawnError::FatalCleanup(error) => {
                    let text = format!("{error:#}");
                    assert!(text.contains("assign failed"), "{text}");
                    assert!(text.contains("job reap timed out"), "{text}");
                }
                other => panic!("expected FatalCleanup, got {other:?}"),
            }

            let temp = TempDir::new("win-sup-fatal-prep-spawn");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Desktop, &body);
            let address = "bc".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ps_exe = powershell_executable();
            let ready_file = temp.path().join("fatal-win-ready");
            let observer_ps1 = temp.path().join("fatal-win-sleep.ps1");
            let shutdown_control = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            write_mock_observer_ps1(
                &observer_ps1,
                "sleep_forever",
                &ready_file,
                shutdown_control.data_dir(),
                &ps_exe,
                &release.genesis,
                None,
            );
            let observer_plan = mock_windows_observer_plan(&layout, &observer_ps1);
            let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
                &observer_plan,
                shutdown_control,
                &ps_exe,
                &release.genesis,
                Some(pins.node_release.tag.as_str()),
            )
            .unwrap();
            let observer_pid = observer.id();
            wait_for_file(&ready_file, Duration::from_secs(10));

            let attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let seen = Arc::clone(&attempts);
            let mut log = Log::stderr_only();
            let err = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(20), Duration::from_millis(20)],
                    retry_cooldown: Duration::from_secs(60),
                    poll_interval: Duration::from_millis(20),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    Err(OwnedPrepChild::map_job_spawn_error(
                        launch::windows_job::JobSpawnError::CleanupFailed {
                            cause: io::Error::other("resume failed"),
                            cleanup: io::Error::other("terminate job failed"),
                        },
                    ))
                },
                |_| unreachable!("fatal prep spawn must abort immediately"),
            )
            .unwrap_err();
            assert_eq!(attempts.load(Ordering::SeqCst), 1);
            assert!(
                format!("{err:#}").contains("terminate job failed"),
                "{err:#}"
            );
            assert_windows_pid_exited(observer_pid);
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );
        }

        #[test]
        fn windows_reconcile_recovers_owner_signed_prior_release_and_fails_closed_on_unknown() {
            let temp = TempDir::new("win-reconcile-prior");
            let body = tiny_model_bytes();
            let (layout, invocation, mut pins, _, _) =
                test_fixture(&temp, LegacyKind::Desktop, &body);
            let platform = Platform::WindowsX86_64;
            let prior_release = write_signed_cached_release(
                &layout.releases_dir(),
                "v0.8.28",
                platform,
                &mut pins,
                [
                    b"prior-v0828-node-binary".as_slice(),
                    b"prior-v0828-cli-binary".as_slice(),
                    b"[chain]\nname = \"prior-v0828\"\n".as_slice(),
                    b"127.0.0.1:9945\n".as_slice(),
                ],
            );
            pins.node_release.tag = "v0.8.29".to_string();
            pins.node_release.version = "0.8.29".to_string();
            let current_dir = layout.releases_dir().join("v0.8.29");
            fs::create_dir_all(&current_dir).unwrap();
            let current_release = VerifiedRelease {
                node: current_dir.join(platform.node_asset()),
                cli: current_dir.join(platform.cli_asset()),
                genesis: current_dir.join(GENESIS_NAME),
                seeds: current_dir.join(SEEDS_NAME),
                dir: current_dir,
            };
            fs::write(&current_release.node, b"current-v0829-node-binary").unwrap();
            fs::write(&current_release.cli, b"current-v0829-cli-binary").unwrap();
            fs::write(&current_release.genesis, b"[chain]\nname = \"v0829\"\n").unwrap();
            fs::write(&current_release.seeds, b"127.0.0.1:9945\n").unwrap();

            let target = WindowsReconcileTarget {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                current_release: &current_release,
                platform,
            };
            let mut log = Log::stderr_only();

            let mut armed_ctl = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            armed_ctl
                .arm_receipt_for_release(
                    &prior_release.node,
                    &prior_release.genesis,
                    Some("v0.8.28"),
                )
                .unwrap();
            let armed_token = armed_ctl.test_token();
            let armed_nonce = armed_ctl.test_armed_nonce().unwrap();
            drop(armed_ctl);

            let ack_only_ctl = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            acknowledge_desktop_shutdown_receipt(
                ack_only_ctl.data_dir(),
                &armed_token,
                &armed_nonce,
                &prior_release.node,
                &prior_release.genesis,
            )
            .unwrap();
            assert_eq!(
                ack_only_ctl.lifecycle_state().unwrap(),
                DesktopShutdownLifecycleState::ArmedAndAcked
            );
            let recovered_acked = reconcile_windows_shutdown_receipt_with(
                &target,
                ack_only_ctl,
                false,
                &mut log,
                |_, _, _, _| unreachable!("ArmedAndAcked prior release must consume without spawn"),
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                recovered_acked.lifecycle_state().unwrap(),
                DesktopShutdownLifecycleState::Clear
            );
            drop(recovered_acked);

            let mut armed_prior = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            armed_prior
                .arm_receipt_for_release(
                    &prior_release.node,
                    &prior_release.genesis,
                    Some("v0.8.28"),
                )
                .unwrap();
            drop(armed_prior);

            let restarted_prior = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            let ready_file = temp.path().join("prior-recovery-ready");
            let prior_ps1 = temp.path().join("mock-prior-recovery.ps1");
            write_mock_observer_ps1(
                &prior_ps1,
                "clean_ack",
                &ready_file,
                restarted_prior.data_dir(),
                &prior_release.node,
                &prior_release.genesis,
                None,
            );
            let mock_ps_plan = mock_windows_observer_plan(&layout, &prior_ps1);
            let mut saw_prior_recovery = false;
            let result = reconcile_windows_shutdown_receipt_with(
                &target,
                restarted_prior,
                false,
                &mut log,
                |plan, control, recovery_release, recovery_tag| {
                    saw_prior_recovery = true;
                    assert_eq!(recovery_tag, "v0.8.28");
                    assert_eq!(recovery_release.node, prior_release.node);
                    let args: Vec<String> = plan
                        .args
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect();
                    assert!(args.contains(&"--no-community".to_string()), "{args:?}");
                    assert!(
                        !args.contains(&"--no-model-autodiscovery".to_string()),
                        "v0.8.28 recovery must not pass --no-model-autodiscovery: {args:?}"
                    );
                    run_windows_recovery_observer_drain(
                        &mock_ps_plan,
                        control,
                        &recovery_release.node,
                        &recovery_release.genesis,
                        Some(recovery_tag),
                        Duration::from_secs(15),
                        Duration::from_millis(20),
                    )
                },
            )
            .unwrap();
            assert!(saw_prior_recovery);
            assert!(result.is_none());
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Clear
            );

            let mut current_armed = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            current_armed
                .arm_receipt_for_release(
                    &current_release.node,
                    &current_release.genesis,
                    Some("v0.8.29"),
                )
                .unwrap();
            drop(current_armed);

            let restarted_current = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            let missing_ready = temp.path().join("current-missing-ack-ready");
            let missing_ps1 = temp.path().join("mock-current-missing-ack.ps1");
            write_mock_observer_ps1(
                &missing_ps1,
                "missing_ack",
                &missing_ready,
                restarted_current.data_dir(),
                &current_release.node,
                &current_release.genesis,
                None,
            );
            let missing_ps_plan = mock_windows_observer_plan(&layout, &missing_ps1);
            let missing_err = reconcile_windows_shutdown_receipt_with(
                &target,
                restarted_current,
                true,
                &mut log,
                |plan, control, recovery_release, recovery_tag| {
                    let args: Vec<String> = plan
                        .args
                        .iter()
                        .map(|arg| arg.to_string_lossy().into_owned())
                        .collect();
                    assert!(args.contains(&"--no-community".to_string()), "{args:?}");
                    assert!(
                        args.contains(&"--no-model-autodiscovery".to_string()),
                        "v0.8.29 recovery must pass --no-model-autodiscovery: {args:?}"
                    );
                    run_windows_recovery_observer_drain(
                        &missing_ps_plan,
                        control,
                        &recovery_release.node,
                        &recovery_release.genesis,
                        Some(recovery_tag),
                        Duration::from_secs(15),
                        Duration::from_millis(20),
                    )
                },
            )
            .err()
            .unwrap();
            assert!(
                format!("{missing_err:#}").contains("pending shutdown receipt preserved"),
                "{missing_err:#}"
            );
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );

            let temp_unknown = TempDir::new("win-reconcile-unknown");
            let (layout_u, invocation_u, pins_u, release_u, _) =
                test_fixture(&temp_unknown, LegacyKind::Desktop, &body);
            fs::write(&release_u.node, b"current-node").unwrap();
            let rogue_exec = temp_unknown.path().join("unsigned-node.exe");
            fs::write(&rogue_exec, b"unsigned-node-binary").unwrap();
            let mut rogue_ctl = DesktopShutdownControl::prepare(&layout_u.data_dir()).unwrap();
            rogue_ctl
                .arm_receipt(&rogue_exec, &release_u.genesis)
                .unwrap();
            drop(rogue_ctl);

            let restarted_rogue = DesktopShutdownControl::prepare(&layout_u.data_dir()).unwrap();
            let unknown_target = WindowsReconcileTarget {
                layout: &layout_u,
                invocation: &invocation_u,
                pins: &pins_u,
                current_release: &release_u,
                platform,
            };
            let unknown_err = reconcile_windows_shutdown_receipt_with(
                &unknown_target,
                restarted_rogue,
                false,
                &mut log,
                |_, _, _, _| unreachable!("unknown prior release must never be launched"),
            )
            .err()
            .unwrap();
            assert!(
                format!("{unknown_err:#}").contains("refusing to bypass durability"),
                "{unknown_err:#}"
            );
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout_u.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );
        }

        #[test]
        fn windows_transient_prep_recovers_after_cooldown_and_terminal_fails_closed() {
            let ps_exe = powershell_executable();

            let temp = TempDir::new("win-sup-cooldown-recover");
            let body = tiny_model_bytes();
            let (layout, invocation, pins, release, archived) =
                test_fixture(&temp, LegacyKind::Desktop, &body);
            let address = "de".repeat(32);
            let ctx = ActivationContext {
                layout: &layout,
                invocation: &invocation,
                pins: &pins,
                release: &release,
                archived: &archived,
                address: &address,
            };
            let ready_file = temp.path().join("win-cd-ready");
            let observer_ps1 = temp.path().join("mock-win-cd-clean.ps1");
            let shutdown_control = DesktopShutdownControl::prepare(&layout.data_dir()).unwrap();
            write_mock_observer_ps1(
                &observer_ps1,
                "clean_ack",
                &ready_file,
                shutdown_control.data_dir(),
                &ps_exe,
                &release.genesis,
                None,
            );
            let observer_plan = mock_windows_observer_plan(&layout, &observer_ps1);
            let mut observer = OwnedObserverChild::spawn_with_shutdown_control(
                &observer_plan,
                shutdown_control,
                &ps_exe,
                &release.genesis,
                Some(pins.node_release.tag.as_str()),
            )
            .unwrap();
            let observer_pid = observer.id();
            wait_for_file(&ready_file, Duration::from_secs(10));

            let model_path = layout.model_destination(&pins.model.file_name);
            layout::ensure_private_dir(&layout.models_dir()).unwrap();
            fs::write(&model_path, &body).unwrap();
            let expected_pin = pins.shard_worker.clone().unwrap();
            let cooldown = Duration::from_millis(90);
            let history: Arc<std::sync::Mutex<Vec<(u32, Instant)>>> =
                Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen_history = Arc::clone(&history);
            let mut log = Log::stderr_only();
            let outcome = supervise_loop(
                &ctx,
                &observer_plan,
                &mut observer,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(15), Duration::from_millis(15)],
                    retry_cooldown: cooldown,
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(15),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |attempt| {
                    seen_history.lock().unwrap().push((attempt, Instant::now()));
                    let code = match attempt {
                        1 | 3 => exit::EX_UNAVAILABLE,
                        2 | 4 => exit::EX_TEMPFAIL,
                        _ => exit::EX_OK,
                    };
                    spawn_exit_code_prep(code)
                },
                |_| {
                    let role = WorkerLaunchRole::CommunityShardWorker {
                        model: model_path.clone(),
                        pin: Box::new(expected_pin.clone()),
                        max_working_set_bytes: 8 * shard_policy::GIB,
                        admitted_max_resident_layers: 6,
                    };
                    let plan = launch::plan_for_role(&layout, &invocation, &pins, &release, &role);
                    Ok(PostPrepResolution::Ready { plan, role })
                },
            )
            .unwrap();

            let recorded = history.lock().unwrap().clone();
            let attempts: Vec<u32> = recorded.iter().map(|(attempt, _)| *attempt).collect();
            assert_eq!(attempts, vec![1, 2, 3, 4, 5]);
            assert!(
                recorded[3].1.saturating_duration_since(recorded[2].1) >= cooldown,
                "Windows attempt 4 must wait at least one cooldown after attempt 3: {recorded:?}"
            );
            assert_windows_pid_exited(observer_pid);
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Clear
            );
            assert!(matches!(outcome, SupervisorOutcome::Promote { .. }));

            let temp_term = TempDir::new("win-sup-terminal");
            let (layout_t, invocation_t, pins_t, release_t, archived_t) =
                test_fixture(&temp_term, LegacyKind::Desktop, &body);
            let ctx_t = ActivationContext {
                layout: &layout_t,
                invocation: &invocation_t,
                pins: &pins_t,
                release: &release_t,
                archived: &archived_t,
                address: &address,
            };
            let term_ready = temp_term.path().join("win-term-ready");
            let term_release = temp_term.path().join("win-term-release");
            let term_ps1 = temp_term.path().join("mock-win-term.ps1");
            let term_ctl = DesktopShutdownControl::prepare(&layout_t.data_dir()).unwrap();
            write_mock_observer_ps1(
                &term_ps1,
                "ignore_shutdown",
                &term_ready,
                term_ctl.data_dir(),
                &ps_exe,
                &release_t.genesis,
                Some(&term_release),
            );
            let term_plan = mock_windows_observer_plan(&layout_t, &term_ps1);
            let mut term_obs = OwnedObserverChild::spawn_with_shutdown_control(
                &term_plan,
                term_ctl,
                &ps_exe,
                &release_t.genesis,
                Some(pins_t.node_release.tag.as_str()),
            )
            .unwrap();
            let term_pid = term_obs.id();
            wait_for_file(&term_ready, Duration::from_secs(10));

            let state_path_t = layout_t.state_file();
            let watcher_t = std::thread::spawn(move || {
                let started = Instant::now();
                let mut saw_stop = false;
                while started.elapsed() < Duration::from_secs(10) {
                    if let Ok(state) = BridgeState::read(&state_path_t)
                        && state.compute.contains("stopped after permanent failure")
                    {
                        saw_stop = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::thread::sleep(Duration::from_millis(160));
                let _ = fs::write(&term_release, b"go");
                saw_stop
            });
            let term_attempts = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let seen_term = Arc::clone(&term_attempts);
            let term_outcome = supervise_loop(
                &ctx_t,
                &term_plan,
                &mut term_obs,
                SuperviseTiming {
                    retry_backoffs: &[Duration::from_millis(15), Duration::from_millis(15)],
                    retry_cooldown: Duration::from_millis(50),
                    poll_interval: Duration::from_millis(15),
                    drain_timeout: Duration::from_secs(5),
                    stop_drain_timeout: Duration::from_secs(5),
                },
                &mut log,
                || None,
                |_| {
                    seen_term.fetch_add(1, Ordering::SeqCst);
                    spawn_exit_code_prep(exit::EX_CONFIG)
                },
                |_| unreachable!("terminal failure must never reach post-prep"),
            )
            .unwrap();
            assert!(watcher_t.join().unwrap());
            assert_eq!(term_outcome, SupervisorOutcome::Exit(0));
            assert_eq!(term_attempts.load(Ordering::SeqCst), 1);
            assert_windows_pid_exited(term_pid);
            assert_eq!(
                desktop_shutdown_lifecycle_state(&layout_t.data_dir()).unwrap(),
                DesktopShutdownLifecycleState::Armed
            );
        }
    }
}
