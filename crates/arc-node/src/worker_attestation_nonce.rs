use arc_crypto::Hash256;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const ATTESTATION_NONCE_DIR_NAME: &str = "community-worker";
pub const ATTESTATION_NONCE_SCHEMA: &str = "arc.community.worker-attestation-nonce.v1";
pub const DURABLE_ATTESTATION_NONCE_BASE: u64 = 1u64 << 63;
pub const COMMUNITY_WORKER_ATTESTATION_CHALLENGE_PERIOD: u64 = 100;
pub const ATTESTATION_NONCE_MAX_FILE_BYTES: u64 = 4 * 1024;

const ATTESTATION_NONCE_INTEGRITY_CONTEXT: &str = "ARC-community-worker-attestation-nonce-v1";
const ATTESTATION_NONCE_LOCK_PAYLOAD: &[u8] = b"arc.community.worker-attestation-nonce-lock.v1\n";

#[derive(Debug, Error)]
pub enum WorkerAttestationNonceError {
    #[error("worker attestation nonce store is already exclusively locked at {}", path.display())]
    AlreadyLocked { path: PathBuf },
    #[error(
        "worker attestation nonce space exhausted for 0x{} at {}",
        worker_address,
        path.display()
    )]
    Exhausted {
        worker_address: String,
        path: PathBuf,
    },
    #[error(
        "worker attestation signing key 0x{actual} does not match durable nonce store identity 0x{expected}"
    )]
    IdentityMismatch { expected: String, actual: String },
    #[error("invalid worker attestation nonce state at {}: {}", path.display(), reason)]
    InvalidState { path: PathBuf, reason: String },
    #[error("failed to sign community worker attestation: {reason}")]
    SigningFailed { reason: String },
    #[error("failed to serialize community worker attestation: {reason}")]
    SerializeFailed { reason: String },
    #[error("worker attestation nonce {} failed at {}: {}", operation, path.display(), source)]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedWorkerAttestationNonce {
    schema: String,
    worker_address: String,
    next_nonce: u64,
    integrity_hash: String,
}

#[derive(Clone, Debug)]
pub struct SignedWorkerAttestation {
    pub nonce: u64,
    pub transaction: arc_types::Transaction,
    pub signed_attestation_hex: String,
}

#[derive(Debug)]
pub struct WorkerAttestationNonceStore {
    store_dir: PathBuf,
    state_path: PathBuf,
    worker_address: Hash256,
    next_nonce: u64,
    lock_file: File,
}

impl Drop for WorkerAttestationNonceStore {
    fn drop(&mut self) {
        let _ = self.lock_file.unlock();
    }
}

impl WorkerAttestationNonceStore {
    pub fn open(
        data_dir: &Path,
        worker_address: Hash256,
    ) -> Result<Self, WorkerAttestationNonceError> {
        let data_dir_metadata = std::fs::symlink_metadata(data_dir).map_err(|source| {
            WorkerAttestationNonceError::Io {
                operation: "inspect data directory",
                path: data_dir.to_path_buf(),
                source,
            }
        })?;
        if data_dir_metadata.file_type().is_symlink() || !data_dir_metadata.is_dir() {
            return Err(WorkerAttestationNonceError::InvalidState {
                path: data_dir.to_path_buf(),
                reason: "data directory is not a real non-symlink directory".to_string(),
            });
        }

        let requested_store_dir = data_dir.join(ATTESTATION_NONCE_DIR_NAME);
        let namespace_lock =
            arc_crypto::secret_file::acquire_private_directory_namespace_lock(&requested_store_dir)
                .map_err(|source| WorkerAttestationNonceError::Io {
                    operation: "acquire private directory namespace lock",
                    path: requested_store_dir.clone(),
                    source,
                })?;
        namespace_lock
            .restore_interrupted()
            .map_err(|source| WorkerAttestationNonceError::Io {
                operation: "restore interrupted private directory rebarrier",
                path: namespace_lock.target().to_path_buf(),
                source,
            })?;

        let store_dir = namespace_lock.target().to_path_buf();
        match arc_crypto::secret_file::validate_private_directory(&store_dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                arc_crypto::secret_file::create_private_directory_tree(&store_dir).map_err(
                    |source| WorkerAttestationNonceError::Io {
                        operation: "create private directory",
                        path: store_dir.clone(),
                        source,
                    },
                )?;
                namespace_lock.rebarrier_existing().map_err(|source| {
                    WorkerAttestationNonceError::Io {
                        operation: "rebarrier private directory",
                        path: store_dir.clone(),
                        source,
                    }
                })?;
                arc_crypto::secret_file::validate_private_directory(&store_dir).map_err(
                    |source| WorkerAttestationNonceError::Io {
                        operation: "validate private directory",
                        path: store_dir.clone(),
                        source,
                    },
                )?;
            }
            Err(source) => {
                return Err(WorkerAttestationNonceError::Io {
                    operation: "validate private directory",
                    path: store_dir,
                    source,
                });
            }
        }

        let worker_hex = worker_address.to_hex();
        let lock_path = store_dir.join(format!(".attestation-nonce-{worker_hex}.lock"));
        match arc_crypto::secret_file::create_new_private(&lock_path) {
            Ok(mut created) => {
                created
                    .write_all(ATTESTATION_NONCE_LOCK_PAYLOAD)
                    .and_then(|()| created.sync_all())
                    .map_err(|source| WorkerAttestationNonceError::Io {
                        operation: "initialize lock file",
                        path: lock_path.clone(),
                        source,
                    })?;
                drop(created);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(source) => {
                return Err(WorkerAttestationNonceError::Io {
                    operation: "create lock file",
                    path: lock_path,
                    source,
                });
            }
        }
        let lock_file =
            arc_crypto::secret_file::open_private_read_write(&lock_path).map_err(|source| {
                WorkerAttestationNonceError::Io {
                    operation: "open lock file",
                    path: lock_path.clone(),
                    source,
                }
            })?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(WorkerAttestationNonceError::AlreadyLocked { path: lock_path });
            }
            Err(std::fs::TryLockError::Error(source)) => {
                return Err(WorkerAttestationNonceError::Io {
                    operation: "acquire exclusive lock",
                    path: lock_path,
                    source,
                });
            }
        }

        let state_path = store_dir.join(format!("attestation-nonce-{worker_hex}.json"));
        let next_nonce = match load_and_validate_state(&state_path, worker_address)? {
            Some(next_nonce) => next_nonce,
            None => {
                let initial = DURABLE_ATTESTATION_NONCE_BASE;
                let encoded = encode_state_record(worker_address, initial)?;
                let published =
                    arc_crypto::secret_file::durably_publish_new_private(&state_path, &encoded)
                        .map_err(|source| WorkerAttestationNonceError::Io {
                            operation: "publish initial state file",
                            path: state_path.clone(),
                            source,
                        })?;
                if !published {
                    return Err(WorkerAttestationNonceError::InvalidState {
                        path: state_path,
                        reason: "state file appeared unexpectedly during initialization"
                            .to_string(),
                    });
                }
                initial
            }
        };

        Ok(Self {
            store_dir,
            state_path,
            worker_address,
            next_nonce,
            lock_file,
        })
    }

    pub fn worker_address(&self) -> Hash256 {
        self.worker_address
    }

    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    pub fn next_nonce(&self) -> u64 {
        self.next_nonce
    }

    pub fn reserve_next_nonce(&mut self) -> Result<u64, WorkerAttestationNonceError> {
        self.reserve_next_nonce_with_persist(arc_crypto::secret_file::durably_replace_private)
    }

    fn reserve_next_nonce_with_persist<F>(
        &mut self,
        persist: F,
    ) -> Result<u64, WorkerAttestationNonceError>
    where
        F: FnOnce(&Path, &[u8]) -> io::Result<()>,
    {
        let allocated = self.next_nonce;
        let next =
            allocated
                .checked_add(1)
                .ok_or_else(|| WorkerAttestationNonceError::Exhausted {
                    worker_address: self.worker_address.to_hex(),
                    path: self.state_path.clone(),
                })?;

        arc_crypto::secret_file::validate_private_directory(&self.store_dir).map_err(|source| {
            WorkerAttestationNonceError::Io {
                operation: "revalidate private directory",
                path: self.store_dir.clone(),
                source,
            }
        })?;
        let on_disk = load_and_validate_state(&self.state_path, self.worker_address)?;
        if on_disk != Some(allocated) {
            return Err(WorkerAttestationNonceError::InvalidState {
                path: self.state_path.clone(),
                reason: format!(
                    "on-disk next_nonce {:?} diverged from owned in-memory counter {}",
                    on_disk, allocated
                ),
            });
        }

        let encoded = encode_state_record(self.worker_address, next)?;
        persist(&self.state_path, &encoded).map_err(|source| WorkerAttestationNonceError::Io {
            operation: "persist next attestation nonce",
            path: self.state_path.clone(),
            source,
        })?;
        self.next_nonce = next;
        Ok(allocated)
    }
}

pub fn reserve_and_sign_community_attestation(
    store: &mut WorkerAttestationNonceStore,
    worker_keypair: &arc_crypto::KeyPair,
    model_id: Hash256,
    input: &str,
    output_hash: Hash256,
    transaction_domain: Option<Hash256>,
) -> Result<SignedWorkerAttestation, WorkerAttestationNonceError> {
    reserve_and_sign_community_attestation_with_persist(
        store,
        worker_keypair,
        model_id,
        input,
        output_hash,
        transaction_domain,
        arc_crypto::secret_file::durably_replace_private,
    )
}

fn reserve_and_sign_community_attestation_with_persist<F>(
    store: &mut WorkerAttestationNonceStore,
    worker_keypair: &arc_crypto::KeyPair,
    model_id: Hash256,
    input: &str,
    output_hash: Hash256,
    transaction_domain: Option<Hash256>,
    persist: F,
) -> Result<SignedWorkerAttestation, WorkerAttestationNonceError>
where
    F: FnOnce(&Path, &[u8]) -> io::Result<()>,
{
    let actual_address = worker_keypair.address();
    if actual_address != store.worker_address() {
        return Err(WorkerAttestationNonceError::IdentityMismatch {
            expected: store.worker_address().to_hex(),
            actual: actual_address.to_hex(),
        });
    }
    let nonce = store.reserve_next_nonce_with_persist(persist)?;
    build_and_sign_community_attestation(
        worker_keypair,
        nonce,
        model_id,
        input,
        output_hash,
        transaction_domain,
    )
}

fn build_and_sign_community_attestation(
    worker_keypair: &arc_crypto::KeyPair,
    nonce: u64,
    model_id: Hash256,
    input: &str,
    output_hash: Hash256,
    transaction_domain: Option<Hash256>,
) -> Result<SignedWorkerAttestation, WorkerAttestationNonceError> {
    let input_hash = arc_crypto::hash_bytes(input.as_bytes());
    let mut transaction = arc_types::Transaction {
        tx_type: arc_types::TxType::InferenceAttestation,
        from: worker_keypair.address(),
        nonce,
        body: arc_types::TxBody::InferenceAttestation(
            arc_types::transaction::InferenceAttestationBody {
                model_id,
                input_hash,
                output_hash,
                challenge_period: COMMUNITY_WORKER_ATTESTATION_CHALLENGE_PERIOD,
                bond: 0,
                beneficiary: None,
            },
        ),
        fee: 0,
        gas_limit: 0,
        hash: Hash256::ZERO,
        signature: arc_crypto::Signature::null(),
        sig_verified: false,
    };
    let sign_result = match transaction_domain {
        Some(domain) => transaction.sign_in_domain(worker_keypair, &domain),
        None => transaction.sign(worker_keypair),
    };
    sign_result.map_err(|error| WorkerAttestationNonceError::SigningFailed {
        reason: format!("{error:?}"),
    })?;
    let serialized = bincode::serialize(&transaction).map_err(|error| {
        WorkerAttestationNonceError::SerializeFailed {
            reason: error.to_string(),
        }
    })?;
    Ok(SignedWorkerAttestation {
        nonce,
        transaction,
        signed_attestation_hex: format!("0x{}", hex::encode(serialized)),
    })
}

fn compute_integrity_hash(schema: &str, worker_address: Hash256, next_nonce: u64) -> Hash256 {
    let mut hasher = blake3::Hasher::new_derive_key(ATTESTATION_NONCE_INTEGRITY_CONTEXT);
    hasher.update(&(schema.len() as u64).to_le_bytes());
    hasher.update(schema.as_bytes());
    hasher.update(&worker_address.0);
    hasher.update(&next_nonce.to_le_bytes());
    Hash256(*hasher.finalize().as_bytes())
}

fn encode_state_record(
    worker_address: Hash256,
    next_nonce: u64,
) -> Result<Vec<u8>, WorkerAttestationNonceError> {
    let record = PersistedWorkerAttestationNonce {
        schema: ATTESTATION_NONCE_SCHEMA.to_string(),
        worker_address: worker_address.to_hex(),
        next_nonce,
        integrity_hash: compute_integrity_hash(
            ATTESTATION_NONCE_SCHEMA,
            worker_address,
            next_nonce,
        )
        .to_hex(),
    };
    let mut encoded = serde_json::to_vec(&record).map_err(|error| {
        WorkerAttestationNonceError::SerializeFailed {
            reason: error.to_string(),
        }
    })?;
    encoded.push(b'\n');
    Ok(encoded)
}

fn load_and_validate_state(
    state_path: &Path,
    expected_worker: Hash256,
) -> Result<Option<u64>, WorkerAttestationNonceError> {
    let file = match arc_crypto::secret_file::open_private(state_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match std::fs::symlink_metadata(state_path) {
                Err(meta_error) if meta_error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Ok(_) => {
                    return Err(WorkerAttestationNonceError::InvalidState {
                        path: state_path.to_path_buf(),
                        reason: "state path is a dangling link or non-regular entry".to_string(),
                    });
                }
                Err(source) => {
                    return Err(WorkerAttestationNonceError::Io {
                        operation: "inspect state file",
                        path: state_path.to_path_buf(),
                        source,
                    });
                }
            }
        }
        Err(source) => {
            return Err(WorkerAttestationNonceError::Io {
                operation: "open state file",
                path: state_path.to_path_buf(),
                source,
            });
        }
    };

    let metadata = file
        .metadata()
        .map_err(|source| WorkerAttestationNonceError::Io {
            operation: "stat state file",
            path: state_path.to_path_buf(),
            source,
        })?;
    if !metadata.is_file() {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: "state path is not a regular file".to_string(),
        });
    }
    if metadata.len() == 0 {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: "state file is empty".to_string(),
        });
    }
    if metadata.len() > ATTESTATION_NONCE_MAX_FILE_BYTES {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: format!(
                "state file length {} exceeds maximum {ATTESTATION_NONCE_MAX_FILE_BYTES} bytes",
                metadata.len()
            ),
        });
    }

    let mut raw = Vec::new();
    file.take(ATTESTATION_NONCE_MAX_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|source| WorkerAttestationNonceError::Io {
            operation: "read state file",
            path: state_path.to_path_buf(),
            source,
        })?;
    if raw.is_empty() {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: "state file is empty".to_string(),
        });
    }
    if raw.len() as u64 > ATTESTATION_NONCE_MAX_FILE_BYTES {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: format!(
                "state file exceeded maximum {ATTESTATION_NONCE_MAX_FILE_BYTES} bytes during read"
            ),
        });
    }

    let record: PersistedWorkerAttestationNonce =
        serde_json::from_slice(&raw).map_err(|error| {
            WorkerAttestationNonceError::InvalidState {
                path: state_path.to_path_buf(),
                reason: format!("malformed JSON state: {error}"),
            }
        })?;

    if record.schema != ATTESTATION_NONCE_SCHEMA {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: format!(
                "unexpected schema {:?}, expected {:?}",
                record.schema, ATTESTATION_NONCE_SCHEMA
            ),
        });
    }

    let expected_hex = expected_worker.to_hex();
    if record.worker_address != expected_hex {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: format!(
                "state worker_address 0x{} does not match expected 0x{expected_hex}",
                record.worker_address
            ),
        });
    }

    let expected_integrity =
        compute_integrity_hash(&record.schema, expected_worker, record.next_nonce).to_hex();
    if record.integrity_hash != expected_integrity {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: "state integrity_hash mismatch".to_string(),
        });
    }

    if record.next_nonce < DURABLE_ATTESTATION_NONCE_BASE {
        return Err(WorkerAttestationNonceError::InvalidState {
            path: state_path.to_path_buf(),
            reason: format!(
                "next_nonce {} is below durable namespace floor {DURABLE_ATTESTATION_NONCE_BASE}",
                record.next_nonce
            ),
        });
    }

    if record.next_nonce == u64::MAX {
        return Err(WorkerAttestationNonceError::Exhausted {
            worker_address: expected_hex,
            path: state_path.to_path_buf(),
        });
    }

    Ok(Some(record.next_nonce))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn test_worker_keypair() -> arc_crypto::KeyPair {
        arc_crypto::KeyPair::generate_ed25519()
    }

    fn read_state_bytes(path: &Path) -> Vec<u8> {
        let mut file = arc_crypto::secret_file::open_private(path).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn fresh_open_migrates_to_high_floor_and_restarts_advance_monotonically() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let address = worker.address();

        let mut store = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        assert_eq!(store.worker_address(), address);
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE);

        let n0 = store.reserve_next_nonce().unwrap();
        let n1 = store.reserve_next_nonce().unwrap();
        assert_eq!(n0, DURABLE_ATTESTATION_NONCE_BASE);
        assert_eq!(n1, DURABLE_ATTESTATION_NONCE_BASE + 1);
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE + 2);
        drop(store);

        let mut reopened = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        assert_eq!(reopened.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE + 2);
        let n2 = reopened.reserve_next_nonce().unwrap();
        assert_eq!(n2, DURABLE_ATTESTATION_NONCE_BASE + 2);
        assert_eq!(reopened.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE + 3);
    }

    #[test]
    fn identical_prompt_across_restarts_yields_distinct_non_legacy_certs() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let model_id = arc_crypto::hash_bytes(b"pinned-canonical-model");
        let output_hash = arc_crypto::hash_bytes(b"!I");
        let domain = Some(arc_crypto::hash_bytes(b"recovery-transaction-domain"));
        let prompt = "Hello";

        let mut legacy_hashes = HashSet::new();
        for legacy_nonce in 0..=16u64 {
            let legacy = build_and_sign_community_attestation(
                &worker,
                legacy_nonce,
                model_id,
                prompt,
                output_hash,
                domain,
            )
            .unwrap();
            assert!(legacy_hashes.insert(legacy.transaction.hash));
        }

        let mut durable_hashes = HashSet::new();
        for restart in 0..3u64 {
            let mut store =
                WorkerAttestationNonceStore::open(dir.path(), worker.address()).unwrap();
            let signed = reserve_and_sign_community_attestation(
                &mut store,
                &worker,
                model_id,
                prompt,
                output_hash,
                domain,
            )
            .unwrap();
            assert_eq!(signed.nonce, DURABLE_ATTESTATION_NONCE_BASE + restart);
            assert!(signed.nonce > 16);
            assert!(!legacy_hashes.contains(&signed.transaction.hash));
            assert!(durable_hashes.insert(signed.transaction.hash));
            signed
                .transaction
                .verify_signature_in_domain(&domain.unwrap())
                .unwrap();
            let raw = hex::decode(signed.signed_attestation_hex.trim_start_matches("0x")).unwrap();
            let decoded: arc_types::Transaction = bincode::deserialize(&raw).unwrap();
            assert_eq!(decoded.hash, signed.transaction.hash);
            assert_eq!(decoded.nonce, signed.nonce);
        }
        assert_eq!(durable_hashes.len(), 3);
    }

    #[test]
    fn persist_before_sign_crash_before_persist_leaves_disk_unchanged_and_never_signs() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let model_id = arc_crypto::hash_bytes(b"model");
        let output_hash = arc_crypto::hash_bytes(b"output");
        let domain = Some(arc_crypto::hash_bytes(b"domain"));

        let mut store = WorkerAttestationNonceStore::open(dir.path(), worker.address()).unwrap();
        let state_path = store.state_path().to_path_buf();
        let bytes_before = read_state_bytes(&state_path);

        let error = reserve_and_sign_community_attestation_with_persist(
            &mut store,
            &worker,
            model_id,
            "Hello",
            output_hash,
            domain,
            |_path, _bytes| Err(io::Error::other("injected disk sync failure")),
        )
        .unwrap_err();
        assert!(matches!(
            error,
            WorkerAttestationNonceError::Io {
                operation: "persist next attestation nonce",
                ..
            }
        ));
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE);
        assert_eq!(read_state_bytes(&state_path), bytes_before);
        drop(store);

        let mut reopened = WorkerAttestationNonceStore::open(dir.path(), worker.address()).unwrap();
        assert_eq!(reopened.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE);
        let signed = reserve_and_sign_community_attestation(
            &mut reopened,
            &worker,
            model_id,
            "Hello",
            output_hash,
            domain,
        )
        .unwrap();
        assert_eq!(signed.nonce, DURABLE_ATTESTATION_NONCE_BASE);
    }

    #[test]
    fn persist_before_sign_crash_after_persist_never_reuses_reserved_nonce() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();

        let mut store = WorkerAttestationNonceStore::open(dir.path(), worker.address()).unwrap();
        let reserved_before_crash = store.reserve_next_nonce().unwrap();
        assert_eq!(reserved_before_crash, DURABLE_ATTESTATION_NONCE_BASE);
        drop(store);

        let mut recovered =
            WorkerAttestationNonceStore::open(dir.path(), worker.address()).unwrap();
        let after_restart = recovered.reserve_next_nonce().unwrap();
        assert_eq!(after_restart, DURABLE_ATTESTATION_NONCE_BASE + 1);
        assert_ne!(after_restart, reserved_before_crash);
    }

    #[test]
    fn overflow_at_u64_max_fails_closed_leaving_file_unchanged_on_reserve_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let address = worker.address();

        let store = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        let state_path = store.state_path().to_path_buf();
        drop(store);

        let near_max = encode_state_record(address, u64::MAX - 1).unwrap();
        arc_crypto::secret_file::durably_replace_private(&state_path, &near_max).unwrap();

        let mut store = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        assert_eq!(store.next_nonce(), u64::MAX - 1);
        let final_usable = store.reserve_next_nonce().unwrap();
        assert_eq!(final_usable, u64::MAX - 1);
        assert_eq!(store.next_nonce(), u64::MAX);

        let exhausted_bytes = read_state_bytes(&state_path);
        let err = store.reserve_next_nonce().unwrap_err();
        assert!(matches!(err, WorkerAttestationNonceError::Exhausted { .. }));
        assert_eq!(store.next_nonce(), u64::MAX);
        assert_eq!(read_state_bytes(&state_path), exhausted_bytes);
        drop(store);

        let reopen_err = WorkerAttestationNonceStore::open(dir.path(), address).unwrap_err();
        assert!(matches!(
            reopen_err,
            WorkerAttestationNonceError::Exhausted { .. }
        ));
        assert_eq!(read_state_bytes(&state_path), exhausted_bytes);
    }

    #[test]
    fn corrupt_truncated_oversized_unknown_field_and_tampered_files_fail_closed_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let address = worker.address();
        let other = test_worker_keypair();

        let store = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        let state_path = store.state_path().to_path_buf();
        drop(store);

        let valid_integrity = compute_integrity_hash(
            ATTESTATION_NONCE_SCHEMA,
            address,
            DURABLE_ATTESTATION_NONCE_BASE,
        )
        .to_hex();
        let bad_schema = serde_json::to_vec(&PersistedWorkerAttestationNonce {
            schema: "arc.community.worker-attestation-nonce.v999".to_string(),
            worker_address: address.to_hex(),
            next_nonce: DURABLE_ATTESTATION_NONCE_BASE,
            integrity_hash: compute_integrity_hash(
                "arc.community.worker-attestation-nonce.v999",
                address,
                DURABLE_ATTESTATION_NONCE_BASE,
            )
            .to_hex(),
        })
        .unwrap();
        let bad_integrity = serde_json::to_vec(&PersistedWorkerAttestationNonce {
            schema: ATTESTATION_NONCE_SCHEMA.to_string(),
            worker_address: address.to_hex(),
            next_nonce: DURABLE_ATTESTATION_NONCE_BASE + 5,
            integrity_hash: valid_integrity.clone(),
        })
        .unwrap();
        let wrong_worker =
            encode_state_record(other.address(), DURABLE_ATTESTATION_NONCE_BASE).unwrap();
        let below_floor = encode_state_record(address, 42).unwrap();
        let unknown_field = format!(
            "{{\"schema\":\"{ATTESTATION_NONCE_SCHEMA}\",\"worker_address\":\"{}\",\"next_nonce\":{},\"integrity_hash\":\"{valid_integrity}\",\"extra\":true}}\n",
            address.to_hex(),
            DURABLE_ATTESTATION_NONCE_BASE
        )
        .into_bytes();
        let oversized = vec![b' '; (ATTESTATION_NONCE_MAX_FILE_BYTES as usize) + 64];

        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("truncated", b"{\"schema\":\"arc".to_vec()),
            ("corrupt", b"not-json-at-all".to_vec()),
            ("unknown_field", unknown_field),
            ("bad_schema", bad_schema),
            ("bad_integrity", bad_integrity),
            ("wrong_worker", wrong_worker),
            ("below_floor", below_floor),
            ("oversized", oversized),
        ];

        for (label, payload) in cases {
            arc_crypto::secret_file::durably_replace_private(&state_path, &payload).unwrap();
            let err = WorkerAttestationNonceStore::open(dir.path(), address).unwrap_err();
            assert!(
                matches!(err, WorkerAttestationNonceError::InvalidState { .. }),
                "case {label} returned unexpected error: {err:?}"
            );
            assert_eq!(
                read_state_bytes(&state_path),
                payload,
                "case {label} must leave invalid file untouched"
            );
        }
    }

    #[test]
    fn signing_key_mismatch_fails_closed_before_advancing_nonce() {
        let dir = tempfile::tempdir().unwrap();
        let worker_a = test_worker_keypair();
        let worker_b = test_worker_keypair();

        let mut store = WorkerAttestationNonceStore::open(dir.path(), worker_a.address()).unwrap();
        let state_path = store.state_path().to_path_buf();
        let bytes_before = read_state_bytes(&state_path);

        let err = reserve_and_sign_community_attestation(
            &mut store,
            &worker_b,
            arc_crypto::hash_bytes(b"model"),
            "Hello",
            arc_crypto::hash_bytes(b"output"),
            None,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            WorkerAttestationNonceError::IdentityMismatch { .. }
        ));
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE);
        assert_eq!(read_state_bytes(&state_path), bytes_before);
    }

    #[test]
    fn distinct_workers_in_same_data_dir_have_isolated_durable_counters() {
        let dir = tempfile::tempdir().unwrap();
        let worker_a = test_worker_keypair();
        let worker_b = test_worker_keypair();

        let mut store_a =
            WorkerAttestationNonceStore::open(dir.path(), worker_a.address()).unwrap();
        let mut store_b =
            WorkerAttestationNonceStore::open(dir.path(), worker_b.address()).unwrap();

        assert_eq!(
            store_a.reserve_next_nonce().unwrap(),
            DURABLE_ATTESTATION_NONCE_BASE
        );
        assert_eq!(
            store_a.reserve_next_nonce().unwrap(),
            DURABLE_ATTESTATION_NONCE_BASE + 1
        );
        assert_eq!(
            store_b.reserve_next_nonce().unwrap(),
            DURABLE_ATTESTATION_NONCE_BASE
        );
        assert_ne!(store_a.state_path(), store_b.state_path());
    }

    #[test]
    fn concurrent_open_for_same_worker_fails_closed_until_owner_drops() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let address = worker.address();

        let first = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        let conflict = WorkerAttestationNonceStore::open(dir.path(), address).unwrap_err();
        assert!(matches!(
            conflict,
            WorkerAttestationNonceError::AlreadyLocked { .. }
        ));
        drop(first);

        let second = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        assert_eq!(second.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE);
    }

    #[test]
    fn non_regular_state_path_and_unix_symlink_targets_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let address = worker.address();

        let store = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        let state_path = store.state_path().to_path_buf();
        drop(store);

        std::fs::remove_file(&state_path).unwrap();
        std::fs::create_dir(&state_path).unwrap();
        let dir_err = WorkerAttestationNonceStore::open(dir.path(), address).unwrap_err();
        assert!(matches!(
            dir_err,
            WorkerAttestationNonceError::Io { .. }
                | WorkerAttestationNonceError::InvalidState { .. }
        ));
        assert!(state_path.is_dir());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            std::fs::remove_dir(&state_path).unwrap();
            let decoy = dir.path().join("decoy.json");
            let decoy_bytes = encode_state_record(address, DURABLE_ATTESTATION_NONCE_BASE).unwrap();
            std::fs::write(&decoy, &decoy_bytes).unwrap();
            symlink(&decoy, &state_path).unwrap();
            let link_err = WorkerAttestationNonceStore::open(dir.path(), address).unwrap_err();
            assert!(matches!(
                link_err,
                WorkerAttestationNonceError::Io { .. }
                    | WorkerAttestationNonceError::InvalidState { .. }
            ));

            std::fs::remove_file(&state_path).unwrap();
            let missing_target = dir.path().join("does-not-exist.json");
            symlink(&missing_target, &state_path).unwrap();
            let dangling_err = WorkerAttestationNonceStore::open(dir.path(), address).unwrap_err();
            assert!(matches!(
                dangling_err,
                WorkerAttestationNonceError::Io { .. }
                    | WorkerAttestationNonceError::InvalidState { .. }
            ));
            assert!(!missing_target.exists());

            let symlink_root = tempfile::tempdir().unwrap();
            let linked_data_dir = symlink_root.path().join("linked-data-dir");
            symlink(dir.path(), &linked_data_dir).unwrap();
            let data_dir_link_err =
                WorkerAttestationNonceStore::open(&linked_data_dir, address).unwrap_err();
            assert!(matches!(
                data_dir_link_err,
                WorkerAttestationNonceError::InvalidState { .. }
            ));

            let store_dir_root = tempfile::tempdir().unwrap();
            let outside_dir = tempfile::tempdir().unwrap();
            let linked_store_dir = store_dir_root.path().join(ATTESTATION_NONCE_DIR_NAME);
            symlink(outside_dir.path(), &linked_store_dir).unwrap();
            let store_dir_link_err =
                WorkerAttestationNonceStore::open(store_dir_root.path(), address).unwrap_err();
            assert!(matches!(
                store_dir_link_err,
                WorkerAttestationNonceError::Io { .. }
            ));
        }
    }

    #[test]
    fn runtime_on_disk_tampering_or_rollback_before_reserve_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let worker = test_worker_keypair();
        let address = worker.address();

        let mut store = WorkerAttestationNonceStore::open(dir.path(), address).unwrap();
        let state_path = store.state_path().to_path_buf();
        assert_eq!(
            store.reserve_next_nonce().unwrap(),
            DURABLE_ATTESTATION_NONCE_BASE
        );

        let rolled_back = encode_state_record(address, DURABLE_ATTESTATION_NONCE_BASE).unwrap();
        arc_crypto::secret_file::durably_replace_private(&state_path, &rolled_back).unwrap();

        let err = reserve_and_sign_community_attestation(
            &mut store,
            &worker,
            arc_crypto::hash_bytes(b"model"),
            "Hello",
            arc_crypto::hash_bytes(b"output"),
            None,
        )
        .unwrap_err();
        assert!(matches!(
            err,
            WorkerAttestationNonceError::InvalidState { .. }
        ));
        assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE + 1);
        assert_eq!(read_state_bytes(&state_path), rolled_back);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let expected =
                encode_state_record(address, DURABLE_ATTESTATION_NONCE_BASE + 1).unwrap();
            arc_crypto::secret_file::durably_replace_private(&state_path, &expected).unwrap();
            std::fs::set_permissions(&state_path, std::fs::Permissions::from_mode(0o644)).unwrap();
            let perm_err = store.reserve_next_nonce().unwrap_err();
            assert!(matches!(perm_err, WorkerAttestationNonceError::Io { .. }));
            assert_eq!(store.next_nonce(), DURABLE_ATTESTATION_NONCE_BASE + 1);
        }
    }
}
