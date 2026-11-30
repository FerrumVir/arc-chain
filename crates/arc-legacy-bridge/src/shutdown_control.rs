use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use arc_crypto::secret_file::{
    DESKTOP_LIFECYCLE_LOCK_FILE_NAME, DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME,
    DESKTOP_SHUTDOWN_CONTROL_DIR_NAME, DesktopShutdownLifecycleState,
    acquire_private_directory_namespace_lock, arm_desktop_shutdown_receipt,
    cancel_desktop_shutdown_receipt_before_spawn, consume_desktop_shutdown_ack,
    create_private_directory_tree, desktop_lifecycle_lock_payload,
    desktop_lifecycle_namespace_proof, desktop_lifecycle_namespace_proof_path,
    desktop_lifecycle_owner_lock_payload, desktop_shutdown_lifecycle_state,
    durably_publish_new_private, durably_remove_private_while_open, durably_replace_private,
    has_exact_desktop_lifecycle_namespace_proof, load_desktop_shutdown_receipt_nonce,
    namespace_path_digest, open_owned_private_read_write_repairing, open_private,
    open_private_read_write, same_private_directory_namespace, validate_desktop_shutdown_ack,
    validate_desktop_shutdown_receipt, validate_private_directory,
};
use rand::RngCore as _;
use zeroize::{Zeroize as _, Zeroizing};

use crate::pins::parse_version;

pub const DESKTOP_SHUTDOWN_TOKEN_FILE_NAME: &str = "token";
pub const DESKTOP_SHUTDOWN_REQUEST_FILE_NAME: &str = "request";
pub const DESKTOP_SHUTDOWN_REQUEST_SCHEMA: &str = "arc.desktop.shutdown.v1";
pub const BRIDGE_ARMED_RELEASE_FILE_NAME: &str = "bridge-armed-release";
const BRIDGE_ARMED_RELEASE_SCHEMA: &str = "arc.legacy-bridge.armed-release.v1";
const NODE_DATA_LOCK_FILE_NAME: &str = ".arc-node.lock";
const DESKTOP_SHUTDOWN_FILE_MAX_BYTES: u64 = 256;
const DESKTOP_SHUTDOWN_PUBLICATION_RETRIES: usize = 250;
const DESKTOP_SHUTDOWN_PUBLICATION_RETRY_DELAY: Duration = Duration::from_millis(20);

struct LifecycleOwnerLock {
    file: File,
}

impl Drop for LifecycleOwnerLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

struct ArmedShutdownReceipt {
    executable: PathBuf,
    genesis: PathBuf,
    nonce: [u8; 32],
    created_this_attempt: bool,
}

impl Drop for ArmedShutdownReceipt {
    fn drop(&mut self) {
        self.nonce.zeroize();
    }
}

pub struct DesktopShutdownControl {
    data_dir: PathBuf,
    token_file: PathBuf,
    request_file: PathBuf,
    armed_release_file: PathBuf,
    token: [u8; 32],
    token_hex: Zeroizing<String>,
    lifecycle_nonce_hex: Zeroizing<String>,
    _owner_lock: LifecycleOwnerLock,
    armed: Option<ArmedShutdownReceipt>,
}

impl Drop for DesktopShutdownControl {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

fn constant_time_eq_32(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right.iter())
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn read_open_private_bounded_text(file: &mut File) -> io::Result<Zeroizing<String>> {
    if file.metadata()?.len() > DESKTOP_SHUTDOWN_FILE_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private desktop shutdown file exceeds its bounded size",
        ));
    }
    let mut text = String::new();
    file.by_ref()
        .take(DESKTOP_SHUTDOWN_FILE_MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > DESKTOP_SHUTDOWN_FILE_MAX_BYTES {
        text.zeroize();
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "private desktop shutdown file exceeds its bounded size",
        ));
    }
    Ok(Zeroizing::new(text))
}

fn read_private_bounded_text(path: &Path) -> io::Result<Zeroizing<String>> {
    let mut file = open_private(path)?;
    read_open_private_bounded_text(&mut file)
}

fn parse_hex_32(trimmed: &str, label: &str) -> io::Result<[u8; 32]> {
    if trimmed.len() != 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} must contain exactly 32 hexadecimal bytes"),
        ));
    }
    let decoded = Zeroizing::new(hex::decode(trimmed).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} is not valid hexadecimal"),
        )
    })?);
    if decoded.len() != 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{label} must contain exactly 32 bytes"),
        ));
    }
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&decoded);
    Ok(bytes)
}

fn validate_release_tag(tag: &str) -> Result<()> {
    let version = tag
        .strip_prefix('v')
        .ok_or_else(|| anyhow!("armed release tag {tag:?} must start with 'v'"))?;
    ensure!(
        parse_version(version).is_some()
            && !tag.contains('/')
            && !tag.contains('\\')
            && !tag.contains(".."),
        "armed release tag {tag:?} is not a canonical semver release tag"
    );
    Ok(())
}

fn remove_private_file_if_present(path: &Path) -> Result<()> {
    match open_private(path) {
        Ok(file) => {
            durably_remove_private_while_open(&file, path).with_context(|| {
                format!(
                    "cannot durably remove private control file {}",
                    path.display()
                )
            })?;
            drop(file);
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "cannot open private control file {} for removal",
                path.display()
            )
        }),
    }
}

fn format_shutdown_request(
    target_pid: u32,
    token_hex: &str,
    nonce: &[u8; 32],
) -> Zeroizing<String> {
    let nonce_hex = Zeroizing::new(hex::encode(nonce));
    Zeroizing::new(format!(
        "{DESKTOP_SHUTDOWN_REQUEST_SCHEMA}\npid={target_pid}\ntoken={token_hex}\nnonce={}\n",
        nonce_hex.as_str(),
    ))
}

fn validate_request_token(existing: &str, expected_token: &[u8; 32]) -> Result<()> {
    let existing_token_hex = existing
        .lines()
        .nth(2)
        .and_then(|line| line.strip_prefix("token="))
        .ok_or_else(|| anyhow!("existing private desktop shutdown request omits its token"))?;
    let existing_token = parse_hex_32(existing_token_hex, "existing desktop shutdown token")
        .map_err(|_| {
            anyhow!("existing private desktop shutdown request is not authenticated by this control capability")
        })?;
    ensure!(
        constant_time_eq_32(expected_token, &existing_token),
        "existing private desktop shutdown request is not authenticated by this control capability"
    );
    Ok(())
}

pub fn may_have_pending_shutdown_state(data_dir: &Path) -> Result<bool> {
    let parent = data_dir
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_parent = match parent.canonicalize() {
        Ok(parent) => parent,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "cannot inspect node data-directory parent {}",
                    parent.display()
                )
            });
        }
    };
    let digest = namespace_path_digest(data_dir)
        .with_context(|| format!("cannot compute namespace digest for {}", data_dir.display()))?;
    let staged = canonical_parent.join(format!(
        ".arc-private-directory-namespace-{digest}.rebarrier"
    ));
    match std::fs::symlink_metadata(&staged) {
        Ok(_) => return Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "cannot inspect interrupted rebarrier path {}",
                    staged.display()
                )
            });
        }
    }
    match std::fs::symlink_metadata(data_dir) {
        Ok(metadata) => {
            ensure!(
                metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
                "node data directory {} must be a real directory",
                data_dir.display()
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("cannot inspect node data directory {}", data_dir.display())
            });
        }
    }
    let canonical_data_dir = data_dir.canonicalize().with_context(|| {
        format!(
            "cannot canonicalize node data directory {}",
            data_dir.display()
        )
    })?;
    let control_dir = canonical_data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    match std::fs::symlink_metadata(&control_dir) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let control_digest = namespace_path_digest(&control_dir).with_context(|| {
                format!(
                    "cannot compute namespace digest for {}",
                    control_dir.display()
                )
            })?;
            let control_staged = canonical_data_dir.join(format!(
                ".arc-private-directory-namespace-{control_digest}.rebarrier"
            ));
            match std::fs::symlink_metadata(&control_staged) {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error).with_context(|| {
                    format!(
                        "cannot inspect interrupted control rebarrier path {}",
                        control_staged.display()
                    )
                }),
            }
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "cannot inspect desktop shutdown control directory {}",
                control_dir.display()
            )
        }),
    }
}

impl DesktopShutdownControl {
    pub fn prepare(data_dir: &Path) -> Result<Self> {
        let parent = data_dir
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canonical_parent = parent.canonicalize().with_context(|| {
            format!(
                "node data-directory parent {} must already exist before desktop shutdown preparation",
                parent.display()
            )
        })?;
        ensure!(
            canonical_parent.is_dir(),
            "node data-directory parent {} is not a directory",
            parent.display()
        );

        let data_namespace_lock =
            acquire_private_directory_namespace_lock(data_dir).with_context(|| {
                format!(
                    "cannot lock node data-directory namespace {}",
                    data_dir.display()
                )
            })?;
        data_namespace_lock.restore_interrupted().with_context(|| {
            format!(
                "cannot restore interrupted node data-directory namespace {}",
                data_dir.display()
            )
        })?;
        let locked_data_dir = data_namespace_lock.target().to_path_buf();
        match std::fs::symlink_metadata(&locked_data_dir) {
            Ok(metadata) => ensure!(
                metadata.file_type().is_dir() && !metadata.file_type().is_symlink(),
                "node data directory {} must be a real directory",
                locked_data_dir.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot inspect node data directory {}", data_dir.display())
                });
            }
        }
        create_private_directory_tree(&locked_data_dir).with_context(|| {
            format!(
                "cannot secure private node data directory {}",
                locked_data_dir.display()
            )
        })?;
        let canonical_data_dir = locked_data_dir.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize node data directory {}",
                locked_data_dir.display()
            )
        })?;
        let same_namespace = canonical_data_dir == locked_data_dir
            || same_private_directory_namespace(&canonical_data_dir, &locked_data_dir)?;
        ensure!(
            same_namespace,
            "node data directory resolved outside its locked namespace: {}",
            canonical_data_dir.display()
        );

        let node_lock_path = canonical_data_dir.join(NODE_DATA_LOCK_FILE_NAME);
        match open_owned_private_read_write_repairing(&node_lock_path) {
            Ok(node_lock) => {
                match node_lock.try_lock() {
                    Ok(()) => {
                        node_lock.unlock().with_context(|| {
                            format!(
                                "cannot release node data lock probe {}",
                                node_lock_path.display()
                            )
                        })?;
                    }
                    Err(std::fs::TryLockError::WouldBlock) => {
                        bail!(
                            "node data directory {} is already locked by another ARC process",
                            canonical_data_dir.display()
                        );
                    }
                    Err(std::fs::TryLockError::Error(error)) => {
                        return Err(error).with_context(|| {
                            format!("cannot probe node data lock {}", node_lock_path.display())
                        });
                    }
                }
                drop(node_lock);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot inspect node data lock {}", node_lock_path.display())
                });
            }
        }

        let control_dir = canonical_data_dir.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        let control_namespace_lock = acquire_private_directory_namespace_lock(&control_dir)
            .with_context(|| {
                format!(
                    "cannot lock desktop shutdown control namespace {}",
                    control_dir.display()
                )
            })?;
        control_namespace_lock
            .restore_interrupted()
            .with_context(|| {
                format!(
                    "cannot restore interrupted desktop shutdown control namespace {}",
                    control_dir.display()
                )
            })?;
        create_private_directory_tree(control_namespace_lock.target()).with_context(|| {
            format!(
                "cannot secure desktop shutdown control directory {}",
                control_dir.display()
            )
        })?;

        let owner_path = control_dir.join(DESKTOP_LIFECYCLE_OWNER_LOCK_FILE_NAME);
        match open_private_read_write(&owner_path) {
            Ok(existing_owner) => {
                match existing_owner.try_lock() {
                    Ok(()) => {
                        existing_owner.unlock().with_context(|| {
                            format!(
                                "cannot release desktop lifecycle owner lock probe {}",
                                owner_path.display()
                            )
                        })?;
                    }
                    Err(std::fs::TryLockError::WouldBlock) => {
                        bail!(
                            "another supervisor already owns the desktop lifecycle lock for {}",
                            canonical_data_dir.display()
                        );
                    }
                    Err(std::fs::TryLockError::Error(error)) => {
                        return Err(error).with_context(|| {
                            format!(
                                "cannot probe desktop lifecycle owner lock {}",
                                owner_path.display()
                            )
                        });
                    }
                }
                drop(existing_owner);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot inspect desktop lifecycle owner lock {}",
                        owner_path.display()
                    )
                });
            }
        }
        let _ = has_exact_desktop_lifecycle_namespace_proof(&canonical_data_dir, &[0u8; 32])
            .with_context(|| {
                format!(
                    "cannot validate existing desktop lifecycle namespace proof beneath {}",
                    canonical_data_dir.display()
                )
            })?;

        control_namespace_lock
            .rebarrier_existing()
            .with_context(|| {
                format!(
                    "cannot rebarrier desktop shutdown control namespace {}",
                    control_dir.display()
                )
            })?;
        drop(control_namespace_lock);
        data_namespace_lock.rebarrier_existing().with_context(|| {
            format!(
                "cannot rebarrier node data-directory namespace {}",
                canonical_data_dir.display()
            )
        })?;

        let mut lifecycle_nonce = Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(lifecycle_nonce.as_mut());
        let proof_path = desktop_lifecycle_namespace_proof_path(&canonical_data_dir)?;
        let proof = desktop_lifecycle_namespace_proof(&canonical_data_dir, &lifecycle_nonce)?;
        durably_replace_private(&proof_path, &proof).with_context(|| {
            format!(
                "cannot durably publish desktop lifecycle namespace proof {}",
                proof_path.display()
            )
        })?;
        ensure!(
            has_exact_desktop_lifecycle_namespace_proof(&canonical_data_dir, &lifecycle_nonce)?,
            "desktop lifecycle namespace proof disappeared after publication: {}",
            proof_path.display()
        );
        for legacy_name in ["lifecycle.namespace-proof", "lifecycle.namespace-proof.v2"] {
            let legacy_path = control_dir.join(legacy_name);
            durably_replace_private(
                &legacy_path,
                b"arc.desktop.lifecycle-namespace.retired-by-v3\n",
            )
            .with_context(|| {
                format!(
                    "cannot install lifecycle namespace downgrade tombstone {}",
                    legacy_path.display()
                )
            })?;
        }
        let lock_path = control_dir.join(DESKTOP_LIFECYCLE_LOCK_FILE_NAME);
        durably_replace_private(
            &lock_path,
            &desktop_lifecycle_lock_payload(&lifecycle_nonce),
        )
        .with_context(|| {
            format!(
                "cannot durably publish desktop lifecycle lock {}",
                lock_path.display()
            )
        })?;
        durably_replace_private(&owner_path, desktop_lifecycle_owner_lock_payload()).with_context(
            || {
                format!(
                    "cannot durably publish desktop lifecycle owner lock {}",
                    owner_path.display()
                )
            },
        )?;
        let owner_file = open_private_read_write(&owner_path).with_context(|| {
            format!(
                "cannot open desktop lifecycle owner lock {}",
                owner_path.display()
            )
        })?;
        match owner_file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!(
                    "desktop lifecycle ownership changed while preparing {}",
                    canonical_data_dir.display()
                );
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot acquire desktop lifecycle owner lock {}",
                        owner_path.display()
                    )
                });
            }
        }
        let owner_lock = LifecycleOwnerLock { file: owner_file };
        drop(data_namespace_lock);

        let token_file = control_dir.join(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
        match std::fs::symlink_metadata(&token_file) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut token_bytes = [0u8; 32];
                rand::rngs::OsRng.fill_bytes(&mut token_bytes);
                let mut token_line = Zeroizing::new(format!("{}\n", hex::encode(token_bytes)));
                token_bytes.zeroize();
                let published = durably_publish_new_private(&token_file, token_line.as_bytes());
                token_line.zeroize();
                published.with_context(|| {
                    format!(
                        "cannot durably publish private desktop shutdown token {}",
                        token_file.display()
                    )
                })?;
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot inspect desktop shutdown token {}",
                        token_file.display()
                    )
                });
            }
        }
        Self::open_validated(
            &canonical_data_dir,
            &control_dir,
            &token_file,
            lifecycle_nonce,
            owner_lock,
        )
    }

    fn open_validated(
        canonical_data_dir: &Path,
        control_dir: &Path,
        token_file: &Path,
        lifecycle_nonce: Zeroizing<[u8; 32]>,
        owner_lock: LifecycleOwnerLock,
    ) -> Result<Self> {
        validate_private_directory(control_dir).with_context(|| {
            format!(
                "desktop shutdown control directory is not private: {}",
                control_dir.display()
            )
        })?;
        ensure!(
            control_dir.file_name() == Some(OsStr::new(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)),
            "desktop shutdown token is outside the named control directory"
        );
        ensure!(
            token_file.file_name() == Some(OsStr::new(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME)),
            "desktop shutdown token has an unexpected filename"
        );
        let canonical_token_file = token_file.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize desktop shutdown token {}",
                token_file.display()
            )
        })?;
        let expected_token_file = control_dir.join(DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
        ensure!(
            canonical_token_file == expected_token_file,
            "desktop shutdown token resolved outside {}",
            control_dir.display()
        );
        let raw_text = read_private_bounded_text(&canonical_token_file).with_context(|| {
            format!(
                "cannot open private desktop shutdown token {}",
                canonical_token_file.display()
            )
        })?;
        let trimmed = raw_text.trim();
        let token = parse_hex_32(trimmed, "desktop shutdown token").with_context(|| {
            format!(
                "invalid private desktop shutdown token {}",
                canonical_token_file.display()
            )
        })?;
        let token_hex = Zeroizing::new(hex::encode(token));
        let lifecycle_nonce_hex = Zeroizing::new(hex::encode(*lifecycle_nonce));
        Ok(Self {
            data_dir: canonical_data_dir.to_path_buf(),
            token_file: canonical_token_file,
            request_file: control_dir.join(DESKTOP_SHUTDOWN_REQUEST_FILE_NAME),
            armed_release_file: control_dir.join(BRIDGE_ARMED_RELEASE_FILE_NAME),
            token,
            token_hex,
            lifecycle_nonce_hex,
            _owner_lock: owner_lock,
            armed: None,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn token_file(&self) -> &Path {
        &self.token_file
    }

    pub fn request_file(&self) -> &Path {
        &self.request_file
    }

    pub fn lifecycle_nonce_hex(&self) -> &str {
        self.lifecycle_nonce_hex.as_str()
    }

    pub fn lifecycle_state(&self) -> Result<DesktopShutdownLifecycleState> {
        desktop_shutdown_lifecycle_state(&self.data_dir)
            .context("failed to inspect desktop shutdown receipt lifecycle state")
    }

    pub fn recorded_armed_release_tag(&self) -> Result<Option<String>> {
        let raw_text = match read_private_bounded_text(&self.armed_release_file) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot read recorded armed release tag {}",
                        self.armed_release_file.display()
                    )
                });
            }
        };
        let mut lines = raw_text.lines();
        ensure!(
            lines.next() == Some(BRIDGE_ARMED_RELEASE_SCHEMA),
            "recorded armed release file has an invalid schema"
        );
        let tag = lines
            .next()
            .and_then(|line| line.strip_prefix("tag="))
            .ok_or_else(|| anyhow!("recorded armed release file omits its tag"))?;
        ensure!(
            lines.next().is_none(),
            "recorded armed release file contains unexpected trailing fields"
        );
        validate_release_tag(tag)?;
        Ok(Some(tag.to_string()))
    }

    pub fn receipt_matches(&self, executable: &Path, genesis: &Path) -> Result<bool> {
        let canonical_executable = executable.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize node executable {} for shutdown receipt check",
                executable.display()
            )
        })?;
        let canonical_genesis = genesis.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize genesis {} for shutdown receipt check",
                genesis.display()
            )
        })?;
        match load_desktop_shutdown_receipt_nonce(
            &self.data_dir,
            &self.token,
            &canonical_executable,
            &canonical_genesis,
        ) {
            Ok(Some(_)) => Ok(true),
            Ok(None) => Ok(false),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(false),
            Err(error) => Err(error).context("failed to inspect existing desktop shutdown receipt"),
        }
    }

    pub fn consume_existing_acked_receipt(&self, executable: &Path, genesis: &Path) -> Result<()> {
        let canonical_executable = executable.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize node executable {} for shutdown ACK consumption",
                executable.display()
            )
        })?;
        let canonical_genesis = genesis.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize genesis {} for shutdown ACK consumption",
                genesis.display()
            )
        })?;
        let prior_nonce = load_desktop_shutdown_receipt_nonce(
            &self.data_dir,
            &self.token,
            &canonical_executable,
            &canonical_genesis,
        )
        .context("failed to validate prior armed shutdown receipt before consuming prior ACK")?
        .ok_or_else(|| {
            anyhow!("prior armed shutdown receipt disappeared while checking prior ACK")
        })?;
        ensure!(
            validate_desktop_shutdown_ack(
                &self.data_dir,
                &self.token,
                &prior_nonce,
                &canonical_executable,
                &canonical_genesis,
            )
            .context("failed to validate prior clean shutdown ACK")?,
            "prior clean shutdown ACK was missing for an ArmedAndAcked shutdown boundary"
        );
        consume_desktop_shutdown_ack(
            &self.data_dir,
            &self.token,
            &prior_nonce,
            &canonical_executable,
            &canonical_genesis,
        )
        .context("failed to consume prior verified clean shutdown ACK/receipt pair")?;
        remove_private_file_if_present(&self.armed_release_file)?;
        Ok(())
    }

    pub fn arm_receipt(&mut self, executable: &Path, genesis: &Path) -> Result<()> {
        self.arm_receipt_for_release(executable, genesis, None)
    }

    pub fn arm_receipt_for_release(
        &mut self,
        executable: &Path,
        genesis: &Path,
        release_tag: Option<&str>,
    ) -> Result<()> {
        if let Some(tag) = release_tag {
            validate_release_tag(tag)?;
        }
        let canonical_executable = executable.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize node executable {} for shutdown receipt binding",
                executable.display()
            )
        })?;
        let canonical_genesis = genesis.canonicalize().with_context(|| {
            format!(
                "cannot canonicalize genesis {} for shutdown receipt binding",
                genesis.display()
            )
        })?;

        let lifecycle_state = self.lifecycle_state()?;
        if lifecycle_state == DesktopShutdownLifecycleState::ArmedAndAcked {
            self.consume_existing_acked_receipt(&canonical_executable, &canonical_genesis)?;
        }

        let arm = arm_desktop_shutdown_receipt(
            &self.data_dir,
            &self.token,
            &canonical_executable,
            &canonical_genesis,
        )
        .context("failed to durably arm desktop shutdown receipt")?;
        if let Some(tag) = release_tag {
            let body = format!("{BRIDGE_ARMED_RELEASE_SCHEMA}\ntag={tag}\n");
            durably_replace_private(&self.armed_release_file, body.as_bytes()).with_context(
                || {
                    format!(
                        "failed to durably record armed release tag {}",
                        self.armed_release_file.display()
                    )
                },
            )?;
        }
        self.armed = Some(ArmedShutdownReceipt {
            executable: canonical_executable,
            genesis: canonical_genesis,
            nonce: arm.nonce,
            created_this_attempt: arm.created_this_attempt,
        });
        Ok(())
    }

    pub fn cancel_before_spawn(&mut self) -> Result<()> {
        let Some(armed) = self.armed.take() else {
            return Ok(());
        };
        if !armed.created_this_attempt {
            return Ok(());
        }
        cancel_desktop_shutdown_receipt_before_spawn(
            &self.data_dir,
            &self.token,
            &armed.nonce,
            &armed.executable,
            &armed.genesis,
        )
        .context("failed to cancel freshly armed desktop shutdown receipt after failed spawn")?;
        remove_private_file_if_present(&self.armed_release_file)?;
        Ok(())
    }

    pub fn validate_armed_receipt(&self) -> Result<bool> {
        let armed = self
            .armed
            .as_ref()
            .ok_or_else(|| anyhow!("desktop shutdown receipt is not armed"))?;
        validate_desktop_shutdown_receipt(
            &self.data_dir,
            &self.token,
            &armed.nonce,
            &armed.executable,
            &armed.genesis,
        )
        .context("failed to validate armed desktop shutdown receipt")
    }

    pub fn publish_shutdown_request(&self, target_pid: u32) -> Result<()> {
        self.publish_shutdown_request_with_budget(
            target_pid,
            DESKTOP_SHUTDOWN_PUBLICATION_RETRIES,
            DESKTOP_SHUTDOWN_PUBLICATION_RETRY_DELAY,
        )
    }

    fn publish_shutdown_request_with_budget(
        &self,
        target_pid: u32,
        retries: usize,
        retry_delay: Duration,
    ) -> Result<()> {
        ensure!(
            target_pid > 0,
            "desktop shutdown request requires a positive target PID"
        );
        let armed = self
            .armed
            .as_ref()
            .ok_or_else(|| anyhow!("desktop shutdown receipt is not armed"))?;
        ensure!(
            self.validate_armed_receipt()?,
            "armed desktop shutdown receipt disappeared before request publication"
        );
        let request = format_shutdown_request(target_pid, self.token_hex.as_str(), &armed.nonce);
        for attempt in 0..retries {
            match durably_publish_new_private(&self.request_file, request.as_bytes()) {
                Ok(true) => return Ok(()),
                Ok(false) => match read_private_bounded_text(&self.request_file) {
                    Ok(existing) if existing.as_str() == request.as_str() => return Ok(()),
                    Ok(existing) => {
                        validate_request_token(existing.as_str(), &self.token)?;
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::NotFound
                                | io::ErrorKind::WouldBlock
                                | io::ErrorKind::InvalidData
                        ) => {}
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!(
                                "cannot validate existing private desktop shutdown request {}",
                                self.request_file.display()
                            )
                        });
                    }
                },
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "cannot atomically publish private desktop shutdown request {}",
                            self.request_file.display()
                        )
                    });
                }
            }
            if attempt + 1 < retries {
                std::thread::sleep(retry_delay);
            }
        }
        bail!("private desktop shutdown request publication did not settle")
    }

    pub fn cancel_unconsumed_shutdown_request(&self, target_pid: u32) -> Result<bool> {
        ensure!(
            target_pid > 0,
            "desktop shutdown request cancellation requires a positive target PID"
        );
        let armed = self
            .armed
            .as_ref()
            .ok_or_else(|| anyhow!("desktop shutdown receipt is not armed"))?;
        let expected = format_shutdown_request(target_pid, self.token_hex.as_str(), &armed.nonce);
        let mut file = match open_private(&self.request_file) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "cannot open private desktop shutdown request {} for cleanup",
                        self.request_file.display()
                    )
                });
            }
        };
        let existing = read_open_private_bounded_text(&mut file).with_context(|| {
            format!(
                "cannot read private desktop shutdown request {} for cleanup",
                self.request_file.display()
            )
        })?;
        if existing.as_str() == expected.as_str() {
            durably_remove_private_while_open(&file, &self.request_file).with_context(|| {
                format!(
                    "cannot durably remove unconsumed private desktop shutdown request {}",
                    self.request_file.display()
                )
            })?;
            drop(file);
            return Ok(true);
        }
        validate_request_token(existing.as_str(), &self.token)?;
        drop(file);
        Ok(false)
    }

    pub fn verify_and_consume_clean_ack(&mut self) -> Result<()> {
        let armed = self
            .armed
            .as_ref()
            .ok_or_else(|| anyhow!("desktop shutdown receipt is not armed"))?;
        let ack_valid = validate_desktop_shutdown_ack(
            &self.data_dir,
            &self.token,
            &armed.nonce,
            &armed.executable,
            &armed.genesis,
        )
        .context(
            "failed to validate authenticated clean shutdown ACK; pending shutdown receipt preserved",
        )?;
        ensure!(
            ack_valid,
            "observer exited without publishing its authenticated clean shutdown ACK; pending shutdown receipt preserved"
        );
        consume_desktop_shutdown_ack(
            &self.data_dir,
            &self.token,
            &armed.nonce,
            &armed.executable,
            &armed.genesis,
        )
        .context("failed to durably consume authenticated clean shutdown ACK/receipt pair")?;
        self.armed = None;
        remove_private_file_if_present(&self.armed_release_file)?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn test_token(&self) -> [u8; 32] {
        self.token
    }

    #[cfg(test)]
    pub(crate) fn test_armed_nonce(&self) -> Option<[u8; 32]> {
        self.armed.as_ref().map(|armed| armed.nonce)
    }

    #[cfg(test)]
    pub(crate) fn test_lifecycle_nonce(&self) -> [u8; 32] {
        parse_hex_32(self.lifecycle_nonce_hex.as_str(), "test lifecycle nonce").unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::test_support::TempDir;
    use arc_crypto::secret_file::{
        acknowledge_desktop_shutdown_receipt, has_active_exact_desktop_lifecycle_namespace_proof,
    };
    use std::fs;

    fn fixture_files(temp: &TempDir) -> (PathBuf, PathBuf, PathBuf) {
        let data_dir = temp.path().join("data");
        let executable = temp.path().join("arc-node-fake");
        let genesis = temp.path().join("genesis.toml");
        fs::write(&executable, b"fake-arc-node-binary").unwrap();
        fs::write(&genesis, b"[chain]\nname = \"test\"\n").unwrap();
        (data_dir, executable, genesis)
    }

    #[test]
    fn prepare_arm_publish_verify_and_consume_clean_ack_roundtrip() {
        let temp = TempDir::new("shutdown-ctl-roundtrip");
        let (data_dir, executable, genesis) = fixture_files(&temp);
        assert!(!may_have_pending_shutdown_state(&data_dir).unwrap());

        let mut control = DesktopShutdownControl::prepare(&data_dir).unwrap();
        assert!(may_have_pending_shutdown_state(&data_dir).unwrap());
        assert!(control.token_file().is_file());
        assert_eq!(control.lifecycle_nonce_hex().len(), 64);
        assert!(
            has_active_exact_desktop_lifecycle_namespace_proof(
                control.data_dir(),
                &control.test_lifecycle_nonce(),
            )
            .unwrap()
        );
        let concurrent_err = DesktopShutdownControl::prepare(&data_dir).err().unwrap();
        assert!(
            format!("{concurrent_err:#}").contains("already owns the desktop lifecycle lock"),
            "{concurrent_err:#}"
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Clear
        );

        control
            .arm_receipt_for_release(&executable, &genesis, Some("v0.8.28"))
            .unwrap();
        assert_eq!(
            control.recorded_armed_release_tag().unwrap().as_deref(),
            Some("v0.8.28")
        );
        assert!(control.receipt_matches(&executable, &genesis).unwrap());
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
        assert!(control.validate_armed_receipt().unwrap());

        let token = control.test_token();
        let nonce = control.test_armed_nonce().unwrap();
        control.publish_shutdown_request(4242).unwrap();
        let request_text = read_private_bounded_text(control.request_file()).unwrap();
        assert_eq!(
            request_text.as_str(),
            format!(
                "{DESKTOP_SHUTDOWN_REQUEST_SCHEMA}\npid=4242\ntoken={}\nnonce={}\n",
                hex::encode(token),
                hex::encode(nonce)
            )
        );
        assert!(control.cancel_unconsumed_shutdown_request(4242).unwrap());
        assert!(!control.request_file().exists());
        assert!(!control.cancel_unconsumed_shutdown_request(4242).unwrap());
        control.publish_shutdown_request(4242).unwrap();

        let missing_err = control.verify_and_consume_clean_ack().unwrap_err();
        let missing_msg = missing_err.to_string();
        assert!(
            missing_msg.contains("without publishing its authenticated clean shutdown ACK"),
            "{missing_err:#}"
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );

        acknowledge_desktop_shutdown_receipt(
            control.data_dir(),
            &token,
            &nonce,
            &executable,
            &genesis,
        )
        .unwrap();
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::ArmedAndAcked
        );

        control.verify_and_consume_clean_ack().unwrap();
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Clear
        );
        assert_eq!(control.recorded_armed_release_tag().unwrap(), None);

        let canonical_dir = control.data_dir().to_path_buf();
        let lifecycle_nonce = control.test_lifecycle_nonce();
        drop(control);
        assert!(
            !has_active_exact_desktop_lifecycle_namespace_proof(&canonical_dir, &lifecycle_nonce)
                .unwrap()
        );
    }

    #[test]
    fn wrong_ack_mismatched_receipt_and_unauthenticated_request_fail_closed_preserving_receipt() {
        let temp = TempDir::new("shutdown-ctl-fail-closed");
        let (data_dir, executable, genesis) = fixture_files(&temp);
        let other_exec = temp.path().join("other-arc-node");
        fs::write(&other_exec, b"different-node-binary").unwrap();

        let mut control = DesktopShutdownControl::prepare(&data_dir).unwrap();
        control
            .arm_receipt_for_release(&executable, &genesis, Some("v0.8.28"))
            .unwrap();
        let nonce = control.test_armed_nonce().unwrap();
        assert!(!control.receipt_matches(&other_exec, &genesis).unwrap());
        drop(control);

        let mut other_control = DesktopShutdownControl::prepare(&data_dir).unwrap();
        let mismatch_err = other_control
            .arm_receipt(&other_exec, &genesis)
            .unwrap_err();
        assert!(
            format!("{mismatch_err:#}").contains("does not match this node identity"),
            "{mismatch_err:#}"
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(other_control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
        drop(other_control);

        let mut control = DesktopShutdownControl::prepare(&data_dir).unwrap();
        control.arm_receipt(&executable, &genesis).unwrap();
        let fake_ack_path = control
            .data_dir()
            .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
            .join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_ACK_FILE_NAME);
        let forged_ack = format!(
            "arc.desktop.shutdown-clean-ack.v1\nnonce={}\nforged=1\n",
            hex::encode([0xAAu8; 32])
        );
        assert!(durably_publish_new_private(&fake_ack_path, forged_ack.as_bytes()).unwrap());
        let bad_ack_err = control.verify_and_consume_clean_ack().unwrap_err();
        assert!(
            format!("{bad_ack_err:#}").contains("does not match this node identity"),
            "{bad_ack_err:#}"
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::ArmedAndAcked
        );
        let _ = fs::remove_file(&fake_ack_path);

        let wrong_token_req = format!(
            "{DESKTOP_SHUTDOWN_REQUEST_SCHEMA}\npid=999\ntoken={}\nnonce={}\n",
            hex::encode([0x11u8; 32]),
            hex::encode(nonce)
        );
        assert!(
            durably_publish_new_private(control.request_file(), wrong_token_req.as_bytes())
                .unwrap()
        );
        let req_err = control
            .publish_shutdown_request_with_budget(4242, 4, Duration::from_millis(5))
            .unwrap_err();
        assert!(
            format!("{req_err:#}").contains("not authenticated by this control capability"),
            "{req_err:#}"
        );
        let cancel_err = control
            .cancel_unconsumed_shutdown_request(4242)
            .unwrap_err();
        assert!(
            format!("{cancel_err:#}").contains("not authenticated by this control capability"),
            "{cancel_err:#}"
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(control.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
    }

    #[test]
    fn publication_waits_for_stale_authenticated_request_to_clear_beyond_one_poll_tick() {
        let temp = TempDir::new("shutdown-ctl-stale-request");
        let (data_dir, executable, genesis) = fixture_files(&temp);

        let mut control = DesktopShutdownControl::prepare(&data_dir).unwrap();
        control.arm_receipt(&executable, &genesis).unwrap();
        let token = control.test_token();
        let nonce = control.test_armed_nonce().unwrap();
        let stale_request = format_shutdown_request(9999, &hex::encode(token), &nonce);
        assert!(
            durably_publish_new_private(control.request_file(), stale_request.as_bytes()).unwrap()
        );

        let request_path = control.request_file().to_path_buf();
        let remover = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(260));
            let file = open_private(&request_path).unwrap();
            durably_remove_private_while_open(&file, &request_path).unwrap();
        });

        control.publish_shutdown_request(4242).unwrap();
        remover.join().unwrap();
        let published = read_private_bounded_text(control.request_file()).unwrap();
        assert!(published.contains("pid=4242\n"), "{}", published.as_str());
    }

    #[test]
    fn cancel_before_spawn_preserves_preexisting_receipt_and_rearm_clears_stale_acked_pair() {
        let temp = TempDir::new("shutdown-ctl-lifecycle");
        let (data_dir, executable, genesis) = fixture_files(&temp);

        let mut first = DesktopShutdownControl::prepare(&data_dir).unwrap();
        first
            .arm_receipt_for_release(&executable, &genesis, Some("v0.8.28"))
            .unwrap();
        first.cancel_before_spawn().unwrap();
        assert_eq!(
            desktop_shutdown_lifecycle_state(first.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Clear
        );
        assert_eq!(first.recorded_armed_release_tag().unwrap(), None);
        drop(first);

        let mut owner = DesktopShutdownControl::prepare(&data_dir).unwrap();
        owner
            .arm_receipt_for_release(&executable, &genesis, Some("v0.8.28"))
            .unwrap();
        let original_nonce = owner.test_armed_nonce().unwrap();
        let owner_token = owner.test_token();
        let canonical_data_dir = owner.data_dir().to_path_buf();
        drop(owner);

        let mut restart = DesktopShutdownControl::prepare(&data_dir).unwrap();
        restart.arm_receipt(&executable, &genesis).unwrap();
        assert_eq!(restart.test_armed_nonce(), Some(original_nonce));
        restart.cancel_before_spawn().unwrap();
        assert_eq!(
            desktop_shutdown_lifecycle_state(&canonical_data_dir).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
        drop(restart);

        acknowledge_desktop_shutdown_receipt(
            &canonical_data_dir,
            &owner_token,
            &original_nonce,
            &executable,
            &genesis,
        )
        .unwrap();
        assert_eq!(
            desktop_shutdown_lifecycle_state(&canonical_data_dir).unwrap(),
            DesktopShutdownLifecycleState::ArmedAndAcked
        );

        let mut next_launch = DesktopShutdownControl::prepare(&data_dir).unwrap();
        next_launch.arm_receipt(&executable, &genesis).unwrap();
        let fresh_nonce = next_launch.test_armed_nonce().unwrap();
        assert_ne!(
            fresh_nonce, original_nonce,
            "a fresh launch must rotate to a new receipt nonce instead of inheriting a stale ACK"
        );
        assert_eq!(
            desktop_shutdown_lifecycle_state(next_launch.data_dir()).unwrap(),
            DesktopShutdownLifecycleState::Armed
        );
    }

    #[cfg(windows)]
    #[test]
    fn prepare_restores_interrupted_windows_data_dir_rebarrier_without_creating_duplicate() {
        use arc_crypto::secret_file::windows_move_path_write_through;

        let temp = TempDir::new("shutdown-ctl-rebarrier");
        let (data_dir, executable, genesis) = fixture_files(&temp);

        let mut initial = DesktopShutdownControl::prepare(&data_dir).unwrap();
        initial
            .arm_receipt_for_release(&executable, &genesis, Some("v0.8.28"))
            .unwrap();
        let original_nonce = initial.test_armed_nonce().unwrap();
        drop(initial);

        let canonical_parent = temp.path().canonicalize().unwrap();
        let staged = canonical_parent.join(format!(
            ".arc-private-directory-namespace-{}.rebarrier",
            namespace_path_digest(&data_dir).unwrap()
        ));
        windows_move_path_write_through(&data_dir, &staged, false).unwrap();
        assert!(!data_dir.exists());
        assert!(staged.is_dir());
        assert!(may_have_pending_shutdown_state(&data_dir).unwrap());

        let mut recovered = DesktopShutdownControl::prepare(&data_dir).unwrap();
        assert!(data_dir.is_dir());
        assert!(!staged.exists());
        recovered.arm_receipt(&executable, &genesis).unwrap();
        assert_eq!(recovered.test_armed_nonce(), Some(original_nonce));
    }
}
