use std::fs;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::store::Store;
use crate::types::NodeConfig;

pub const QUESTION_FILE: &str = "legacy-compute-question.json";
pub const V07_DATA_DIR: &str = "~/.arc";
const MAX_QUESTION_FILE_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyComputeQuestion {
    previous_role: String,
    previous_model_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingModelVerification {
    SavedSelection {
        configured_model_path: String,
        resolved_path: PathBuf,
    },
    LegacyQuestionCandidate {
        candidate_path: PathBuf,
    },
}

#[derive(Debug, Default)]
pub struct StartupActivation {
    pub compute_enabled: bool,
    pub changed: bool,
    pub pending_model_verification: Option<PendingModelVerification>,
    pub cleared_legacy_question: bool,
    pub persist_error: Option<anyhow::Error>,
    pub cleanup_error: Option<anyhow::Error>,
}

pub fn config_uses_v07_layout(config: &NodeConfig, home: &Path) -> bool {
    config.data_dir == V07_DATA_DIR || expand_against(&config.data_dir, home) == v07_root(home)
}

fn v07_root(home: &Path) -> PathBuf {
    home.join(".arc")
}

fn expand_against(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

fn read_legacy_question(dir: &Path) -> Option<LegacyComputeQuestion> {
    let path = dir.join(QUESTION_FILE);
    let link_meta = fs::symlink_metadata(&path).ok()?;
    if crate::commands::is_symlink_or_reparse(&link_meta)
        || !link_meta.file_type().is_file()
        || link_meta.len() > MAX_QUESTION_FILE_BYTES
    {
        return None;
    }
    let mut open_options = fs::OpenOptions::new();
    open_options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = open_options.open(&path).ok()?;
    let opened_meta = file.metadata().ok()?;
    if crate::commands::is_symlink_or_reparse(&opened_meta)
        || !opened_meta.file_type().is_file()
        || opened_meta.len() > MAX_QUESTION_FILE_BYTES
    {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if opened_meta.dev() != link_meta.dev() || opened_meta.ino() != link_meta.ino() {
            return None;
        }
    }
    let mut bytes = Vec::new();
    file.take(MAX_QUESTION_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_QUESTION_FILE_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn expand_model_candidate(raw: &str, home: &Path) -> Option<PathBuf> {
    if raw.is_empty()
        || raw.contains('\0')
        || raw
            .split(['/', '\\'])
            .any(|segment| segment == "." || segment == "..")
    {
        return None;
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
            return None;
        }
        return Some(home.join(rest));
    }
    if raw.starts_with('~') {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_absolute().then_some(path)
}

fn bounded_legacy_question_model_candidate(raw: &str, home: &Path) -> Option<PathBuf> {
    let candidate = expand_model_candidate(raw, home)?;
    if candidate
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    let file_name = candidate.file_name()?;
    let file_name_str = file_name.to_str()?;
    if file_name_str.is_empty()
        || file_name_str == "."
        || file_name_str == ".."
        || file_name_str.contains('/')
        || file_name_str.contains('\\')
    {
        return None;
    }
    let parent = candidate.parent()?;
    let arc_dir = home.join(".arc");
    let models_dir = arc_dir.join("models");
    let arc_meta = fs::symlink_metadata(&arc_dir).ok()?;
    if crate::commands::is_symlink_or_reparse(&arc_meta) || !arc_meta.file_type().is_dir() {
        return None;
    }
    let models_meta = fs::symlink_metadata(&models_dir).ok()?;
    if crate::commands::is_symlink_or_reparse(&models_meta) || !models_meta.file_type().is_dir() {
        return None;
    }
    let canonical_models_dir = fs::canonicalize(&models_dir).ok()?;
    if parent != models_dir && parent != canonical_models_dir {
        return None;
    }
    let safe_path = canonical_models_dir.join(file_name);
    let file_meta = fs::symlink_metadata(&safe_path).ok()?;
    if crate::commands::is_symlink_or_reparse(&file_meta) || !file_meta.file_type().is_file() {
        return None;
    }
    let canonical_file = fs::canonicalize(&safe_path).ok()?;
    if canonical_file != safe_path
        || canonical_file.parent() != Some(canonical_models_dir.as_path())
    {
        return None;
    }
    Some(models_dir.join(file_name))
}

pub fn clear(dir: &Path) -> anyhow::Result<()> {
    let path = dir.join(QUESTION_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_dir() && !crate::commands::is_symlink_or_reparse(&meta) => {
            anyhow::bail!(
                "refusing to remove directory at obsolete legacy compute question path {}",
                path.display()
            );
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn activate_existing_install_at_startup(
    store: &mut Store,
    app_data_dir: &Path,
    home: &Path,
    ram_gb: u64,
    logical_cores: u32,
) -> StartupActivation {
    if store.identity.is_none() || store.config.is_none() {
        return StartupActivation::default();
    }
    let question_present = !matches!(
        fs::symlink_metadata(app_data_dir.join(QUESTION_FILE)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    );
    let question = if question_present {
        read_legacy_question(app_data_dir)
    } else {
        None
    };

    let before = store.config.clone();
    let eligible = crate::commands::tier_for_ram_gb(ram_gb) != "none";

    let saved_worker_verification = if eligible {
        store.config.as_ref().and_then(|config| {
            if config.compute_consent != Some(false) && config.role == "worker" {
                config
                    .model_path
                    .as_deref()
                    .map(|raw| PendingModelVerification::SavedSelection {
                        configured_model_path: raw.to_string(),
                        resolved_path: crate::paths::expand_tilde_in(raw, home),
                    })
            } else {
                None
            }
        })
    } else {
        None
    };

    let legacy_question_verification = if eligible
        && store.config.as_ref().is_some_and(|config| {
            config.compute_consent != Some(false) && config.model_path.is_none()
        }) {
        question
            .as_ref()
            .filter(|record| record.previous_role == "worker")
            .and_then(|record| record.previous_model_path.as_deref())
            .and_then(|raw| bounded_legacy_question_model_candidate(raw, home))
            .map(
                |candidate_path| PendingModelVerification::LegacyQuestionCandidate {
                    candidate_path,
                },
            )
    } else {
        None
    };

    let changed = crate::commands::apply_compute_default(store, ram_gb, logical_cores);

    if changed {
        if let Err(error) = store.save_to(app_data_dir) {
            store.config = before;
            return StartupActivation {
                compute_enabled: false,
                changed: false,
                pending_model_verification: None,
                cleared_legacy_question: false,
                persist_error: Some(error),
                cleanup_error: None,
            };
        }
    }

    let pending_model_verification = saved_worker_verification.or(legacy_question_verification);
    let retain_model_candidate = matches!(
        &pending_model_verification,
        Some(PendingModelVerification::LegacyQuestionCandidate { .. })
    );
    let (cleared_legacy_question, cleanup_error) = if question_present && !retain_model_candidate {
        match clear(app_data_dir) {
            Ok(()) => (true, None),
            Err(error) => (false, Some(error)),
        }
    } else {
        (false, None)
    };

    let compute_enabled = eligible
        && store
            .config
            .as_ref()
            .is_some_and(crate::commands::compute_contribution_enabled);

    StartupActivation {
        compute_enabled,
        changed,
        pending_model_verification,
        cleared_legacy_question,
        persist_error: None,
        cleanup_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::background_promotion::{
        plan_tick, DownloadConditions, InactiveReason, PowerSource, PromotionFacts, SkipReason,
        TickPlan,
    };
    use crate::commands::{
        compute_contribution_enabled, compute_reconcile_action, promotion_need,
        startup_promotion_skip_reason, ComputeReconcileAction, PromotionNeed,
    };
    use crate::start_fence::{
        after_startup_reconciliation, at_launch, check as check_start_fence, StartAccess,
        StartFence,
    };
    use crate::types::Identity;

    const V07_DESKTOP_STORES: &str =
        include_str!("../../../tests/legacy-bridge/fixtures/v07-desktop-stores.json");

    struct Machine {
        root: tempfile::TempDir,
    }

    impl Machine {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn home(&self) -> PathBuf {
            self.root.path().join("home")
        }

        fn arc_root(&self) -> PathBuf {
            self.home().join(".arc")
        }

        fn models_dir(&self) -> PathBuf {
            self.arc_root().join("models")
        }

        fn app_data(&self) -> PathBuf {
            self.root
                .path()
                .join("app-data")
                .join("network.arc.desktop")
        }

        fn install_store(&self, store: &Store) {
            fs::create_dir_all(self.arc_root()).unwrap();
            store.save_to(&self.app_data()).unwrap();
        }

        fn write_model_stub(&self, file_name: &str) -> PathBuf {
            fs::create_dir_all(self.models_dir()).unwrap();
            let path = self.models_dir().join(file_name);
            fs::write(&path, b"fixture-model-stub").unwrap();
            path
        }

        fn write_legacy_question(&self, previous_role: &str, previous_model_path: Option<&str>) {
            fs::create_dir_all(self.app_data()).unwrap();
            let payload = serde_json::json!({
                "previousRole": previous_role,
                "previousModelPath": previous_model_path,
                "detectedBy": "v0.7 chain data was fenced on this launch",
                "recordedUnixMs": 1_767_225_600_000u64,
            });
            fs::write(
                self.app_data().join(QUESTION_FILE),
                serde_json::to_vec_pretty(&payload).unwrap(),
            )
            .unwrap();
        }

        fn v07_node_ran(&self) {
            fs::create_dir_all(self.arc_root()).unwrap();
            fs::write(self.arc_root().join("state.wal"), b"v0.7 wal").unwrap();
        }

        fn launch(&self, ram_gb: u64, logical_cores: u32) -> (Store, StartupActivation) {
            let mut store = Store::load_from(&self.app_data());
            let fenced_this_launch = match store.config.as_ref() {
                Some(config) => {
                    let legacy_dir = expand_against(&config.data_dir, &self.home());
                    store
                        .protect_legacy_v07_data_at(&legacy_dir)
                        .unwrap()
                        .is_some()
                }
                None => false,
            };
            if fenced_this_launch {
                store.save_to(&self.app_data()).unwrap();
            }
            let activation = activate_existing_install_at_startup(
                &mut store,
                &self.app_data(),
                &self.home(),
                ram_gb,
                logical_cores,
            );
            (store, activation)
        }
    }

    fn v07_store(name: &str) -> Store {
        let fixture: serde_json::Value = serde_json::from_str(V07_DESKTOP_STORES).unwrap();
        serde_json::from_value(fixture["stores"][name]["store"].clone()).unwrap()
    }

    fn test_identity() -> Identity {
        Identity {
            address: "0x00000000000000000000000000000000000000a7".to_string(),
            public_key: "00000000000000000000000000000000000000000000000000000000000000a7"
                .to_string(),
            seed_phrase: "fixture seed phrase kept intact across activation".to_string(),
            created_at: 1_767_225_600_000,
        }
    }

    fn held_observer_store(consent: Option<bool>) -> Store {
        Store {
            identity: Some(test_identity()),
            config: Some(NodeConfig {
                role: "observer".into(),
                model_path: None,
                compute_consent: consent,
                ..NodeConfig::default()
            }),
            ..Store::default()
        }
    }

    struct StubConditions {
        power: PowerSource,
        metered: Option<bool>,
    }

    impl DownloadConditions for StubConditions {
        fn power_source(&self) -> PowerSource {
            self.power
        }

        fn network_metered(&self) -> Option<bool> {
            self.metered
        }
    }

    #[test]
    fn every_released_v07_desktop_store_activates_without_hashing_or_legacy_question() {
        let fixture: serde_json::Value = serde_json::from_str(V07_DESKTOP_STORES).unwrap();
        let tags = fixture["tags"].as_array().unwrap();
        assert_eq!(tags.len(), 11);
        let shapes = fixture["stores"].as_object().unwrap();

        for tag in tags {
            for (shape, _) in shapes {
                for node_ran in [false, true] {
                    let label = format!("{tag} {shape} node_ran={node_ran}");
                    let machine = Machine::new();
                    let original_store = v07_store(shape);
                    let original_config = original_store.config.clone().unwrap();
                    let original_seed = original_store
                        .identity
                        .as_ref()
                        .unwrap()
                        .seed_phrase
                        .clone();
                    assert_eq!(original_config.data_dir, V07_DATA_DIR, "{label}");
                    machine.install_store(&original_store);
                    if node_ran {
                        machine.v07_node_ran();
                    }

                    let (store, activation) = machine.launch(32, 16);
                    assert!(activation.compute_enabled, "{label}");
                    assert!(activation.changed, "{label}");
                    assert!(activation.persist_error.is_none(), "{label}");
                    assert!(activation.cleanup_error.is_none(), "{label}");
                    assert!(!machine.app_data().join(QUESTION_FILE).exists(), "{label}");

                    assert_eq!(
                        store.identity.as_ref().unwrap().seed_phrase,
                        original_seed,
                        "{label}"
                    );
                    let config = store.config.as_ref().unwrap();
                    assert_eq!(config.compute_consent, Some(true), "{label}");
                    assert!(compute_contribution_enabled(config), "{label}");
                    assert_eq!(config.rpc_port, original_config.rpc_port, "{label}");
                    assert_eq!(config.p2p_port, original_config.p2p_port, "{label}");
                    assert_eq!(config.auto_start, original_config.auto_start, "{label}");
                    assert_eq!(config.auto_update, original_config.auto_update, "{label}");
                    assert_eq!(config.role, original_config.role, "{label}");
                    assert_eq!(config.model_path, original_config.model_path, "{label}");
                    if node_ran {
                        assert!(config.data_dir.contains("data-v3"), "{label}");
                        assert!(store.data_migration_notice.is_some(), "{label}");
                    }
                    if original_config.role == "worker" {
                        let raw = original_config.model_path.as_deref().unwrap();
                        assert_eq!(
                            activation.pending_model_verification,
                            Some(PendingModelVerification::SavedSelection {
                                configured_model_path: raw.to_string(),
                                resolved_path: crate::paths::expand_tilde_in(raw, &machine.home()),
                            }),
                            "{label}"
                        );
                        assert!(!config.compute_default_notice_pending, "{label}");
                        assert_eq!(promotion_need(config, 32), PromotionNeed::Ready, "{label}");
                    } else {
                        assert_eq!(activation.pending_model_verification, None, "{label}");
                        assert!(config.compute_default_notice_pending, "{label}");
                        assert_eq!(config.worker_threads, Some(4), "{label}");
                        assert_eq!(
                            promotion_need(config, 32),
                            PromotionNeed::Promote,
                            "{label}"
                        );
                    }

                    let persisted = Store::load_from(&machine.app_data()).config.unwrap();
                    assert_eq!(persisted.compute_consent, Some(true), "{label}");
                    assert_eq!(persisted.model_path, original_config.model_path, "{label}");
                    assert_eq!(persisted.data_dir, config.data_dir, "{label}");
                }
            }
        }
    }

    #[test]
    fn existing_none_consent_worker_preserves_custom_absolute_model_path_outside_arc_models() {
        let machine = Machine::new();
        let custom_dir = machine.root.path().join("external-nvme").join("models");
        fs::create_dir_all(&custom_dir).unwrap();
        let custom_model = custom_dir.join("canonical-llama2.gguf");
        fs::write(&custom_model, b"custom-path-model-stub").unwrap();
        let custom_str = custom_model.to_string_lossy().into_owned();

        let worker_store = Store {
            identity: Some(test_identity()),
            config: Some(NodeConfig {
                role: "worker".into(),
                model_path: Some(custom_str.clone()),
                compute_consent: None,
                worker_threads: Some(5),
                ..NodeConfig::default()
            }),
            ..Store::default()
        };
        machine.install_store(&worker_store);

        let (store, activation) = machine.launch(32, 16);
        assert!(activation.compute_enabled);
        assert!(activation.changed);
        assert!(activation.persist_error.is_none());
        assert_eq!(
            activation.pending_model_verification,
            Some(PendingModelVerification::SavedSelection {
                configured_model_path: custom_str.clone(),
                resolved_path: custom_model.clone(),
            })
        );
        let config = store.config.as_ref().unwrap();
        assert_eq!(config.role, "worker");
        assert_eq!(config.model_path.as_deref(), Some(custom_str.as_str()));
        assert_eq!(config.compute_consent, Some(true));
        assert_eq!(config.worker_threads, Some(5));
        assert!(!config.compute_default_notice_pending);

        let persisted = Store::load_from(&machine.app_data()).config.unwrap();
        assert_eq!(persisted.role, "worker");
        assert_eq!(persisted.model_path.as_deref(), Some(custom_str.as_str()));
        assert_eq!(persisted.compute_consent, Some(true));

        let (_, restarted) = machine.launch(32, 16);
        assert!(!restarted.changed);
        assert_eq!(
            restarted.pending_model_verification, activation.pending_model_verification,
            "durable enrollment must not discard unfinished verification on restart"
        );
    }

    #[test]
    fn legacy_model_candidate_survives_restart_until_selected_model_is_durable() {
        let machine = Machine::new();
        let model = machine.write_model_stub("previous-worker-model.gguf");
        machine.install_store(&held_observer_store(None));
        machine.write_legacy_question("worker", Some(model.to_str().unwrap()));

        let (_, first) = machine.launch(32, 16);
        let bytes_after_enrollment = fs::read(machine.app_data().join("store.json")).unwrap();
        let (mut store, second) = machine.launch(32, 16);
        assert!(first.compute_enabled);
        assert!(second.compute_enabled);
        assert!(!second.changed);
        assert_eq!(
            second.pending_model_verification, first.pending_model_verification,
            "a cancelled preparation must retain its model candidate across app restart"
        );
        assert!(matches!(
            second.pending_model_verification,
            Some(PendingModelVerification::LegacyQuestionCandidate { .. })
        ));
        assert!(machine.app_data().join(QUESTION_FILE).exists());
        assert_eq!(
            fs::read(machine.app_data().join("store.json")).unwrap(),
            bytes_after_enrollment
        );

        let config = store.config.as_mut().unwrap();
        config.role = "worker".into();
        config.model_path = Some(model.to_string_lossy().into_owned());
        store.save_to(&machine.app_data()).unwrap();

        let (restored, third) = machine.launch(32, 16);
        assert!(!third.changed);
        assert!(third.cleared_legacy_question);
        assert!(!machine.app_data().join(QUESTION_FILE).exists());
        assert_eq!(
            third.pending_model_verification,
            Some(PendingModelVerification::SavedSelection {
                configured_model_path: model.to_string_lossy().into_owned(),
                resolved_path: model.clone(),
            })
        );
        assert_eq!(
            restored.config.unwrap().model_path.as_deref(),
            model.to_str()
        );
    }

    #[test]
    fn stored_unanswered_legacy_question_queues_bounded_candidate_for_async_verification() {
        for use_tilde in [true, false] {
            let machine = Machine::new();
            let model = machine.write_model_stub("llama-2-7b-chat.Q4_K_M.gguf");
            let recorded_path = if use_tilde {
                "~/.arc/models/llama-2-7b-chat.Q4_K_M.gguf".to_string()
            } else {
                model.to_string_lossy().into_owned()
            };
            machine.install_store(&held_observer_store(None));
            machine.write_legacy_question("worker", Some(&recorded_path));

            let (store, activation) = machine.launch(32, 24);
            assert!(activation.compute_enabled);
            assert!(activation.changed);
            assert_eq!(
                activation.pending_model_verification,
                Some(PendingModelVerification::LegacyQuestionCandidate {
                    candidate_path: model.clone(),
                })
            );
            assert!(!activation.cleared_legacy_question);
            assert!(activation.persist_error.is_none());
            assert!(activation.cleanup_error.is_none());
            assert!(machine.app_data().join(QUESTION_FILE).exists());

            let config = store.config.as_ref().unwrap();
            assert_eq!(config.role, "observer");
            assert_eq!(config.model_path, None);
            assert_eq!(config.compute_consent, Some(true));
            assert!(config.compute_default_notice_pending);
            assert_eq!(config.worker_threads, Some(6));
            assert_eq!(promotion_need(config, 32), PromotionNeed::Promote);
        }

        let machine = Machine::new();
        machine.install_store(&held_observer_store(None));
        machine.write_legacy_question("observer", None);
        let (store, activation) = machine.launch(32, 24);
        assert!(activation.compute_enabled);
        assert!(activation.changed);
        assert_eq!(activation.pending_model_verification, None);
        assert!(activation.cleared_legacy_question);
        assert!(!machine.app_data().join(QUESTION_FILE).exists());
        let config = store.config.as_ref().unwrap();
        assert_eq!(config.role, "observer");
        assert_eq!(config.model_path, None);
        assert_eq!(config.compute_consent, Some(true));
        assert!(config.compute_default_notice_pending);
        assert_eq!(config.worker_threads, Some(6));
        assert_eq!(promotion_need(config, 32), PromotionNeed::Promote);
    }

    #[test]
    fn malicious_legacy_question_model_paths_are_rejected_without_probing_outside_models_dir() {
        let machine = Machine::new();
        fs::create_dir_all(machine.models_dir()).unwrap();
        let outside_dir = machine.home().join("outside");
        fs::create_dir_all(&outside_dir).unwrap();
        let outside_model = outside_dir.join("standard.gguf");
        fs::write(&outside_model, b"outside-model").unwrap();
        let nested_dir = machine.models_dir().join("nested");
        fs::create_dir_all(&nested_dir).unwrap();
        let nested_model = nested_dir.join("standard.gguf");
        fs::write(&nested_model, b"nested-model").unwrap();
        let dir_as_model = machine.models_dir().join("dir-model.gguf");
        fs::create_dir_all(&dir_as_model).unwrap();

        let unsafe_paths = vec![
            "/etc/passwd".to_string(),
            outside_model.to_string_lossy().into_owned(),
            "//attacker/share/standard.gguf".to_string(),
            "\\\\attacker\\share\\standard.gguf".to_string(),
            format!(
                "{}/../outside/standard.gguf",
                machine.models_dir().display()
            ),
            "~/.arc/models/../models/standard.gguf".to_string(),
            "~/.arc/models/./standard.gguf".to_string(),
            nested_model.to_string_lossy().into_owned(),
            "standard.gguf".to_string(),
            ".arc/models/standard.gguf".to_string(),
            "~other/.arc/models/standard.gguf".to_string(),
            "~/.arc/models/standard.gguf\0".to_string(),
            dir_as_model.to_string_lossy().into_owned(),
        ];

        for candidate in unsafe_paths {
            machine.install_store(&held_observer_store(None));
            machine.write_legacy_question("worker", Some(&candidate));
            let (store, activation) = machine.launch(32, 16);
            assert_eq!(
                activation.pending_model_verification, None,
                "unsafe question-record path must be rejected: {candidate}"
            );
            assert!(activation.cleared_legacy_question, "{candidate}");
            assert!(activation.compute_enabled, "{candidate}");
            let config = store.config.unwrap();
            assert_eq!(config.role, "observer", "{candidate}");
            assert_eq!(config.model_path, None, "{candidate}");
            assert_eq!(config.compute_consent, Some(true), "{candidate}");
            assert_eq!(
                promotion_need(&config, 32),
                PromotionNeed::Promote,
                "{candidate}"
            );
        }

        #[cfg(unix)]
        {
            let link_file = machine.models_dir().join("symlink.gguf");
            std::os::unix::fs::symlink(&outside_model, &link_file).unwrap();
            machine.install_store(&held_observer_store(None));
            machine.write_legacy_question("worker", Some(link_file.to_str().unwrap()));
            let (store, activation) = machine.launch(32, 16);
            assert_eq!(activation.pending_model_verification, None);
            assert_eq!(store.config.unwrap().model_path, None);

            let symlink_models_machine = Machine::new();
            let real_dir = symlink_models_machine.home().join("real-models");
            fs::create_dir_all(&real_dir).unwrap();
            fs::write(real_dir.join("standard.gguf"), b"stub").unwrap();
            fs::create_dir_all(symlink_models_machine.arc_root()).unwrap();
            std::os::unix::fs::symlink(&real_dir, symlink_models_machine.models_dir()).unwrap();
            symlink_models_machine.install_store(&held_observer_store(None));
            symlink_models_machine
                .write_legacy_question("worker", Some("~/.arc/models/standard.gguf"));
            let (store, activation) = symlink_models_machine.launch(32, 16);
            assert_eq!(activation.pending_model_verification, None);
            assert_eq!(store.config.unwrap().model_path, None);

            let symlink_arc_machine = Machine::new();
            let real_arc = symlink_arc_machine.home().join("real-arc");
            fs::create_dir_all(real_arc.join("models")).unwrap();
            fs::write(real_arc.join("models").join("standard.gguf"), b"stub").unwrap();
            std::os::unix::fs::symlink(&real_arc, symlink_arc_machine.arc_root()).unwrap();
            held_observer_store(None)
                .save_to(&symlink_arc_machine.app_data())
                .unwrap();
            symlink_arc_machine
                .write_legacy_question("worker", Some("~/.arc/models/standard.gguf"));
            let (store, activation) = symlink_arc_machine.launch(32, 16);
            assert_eq!(activation.pending_model_verification, None);
            assert_eq!(store.config.unwrap().model_path, None);
        }
    }

    #[test]
    fn corrupt_oversized_or_symlinked_legacy_question_still_activates_and_cleans_up_safely() {
        let machine = Machine::new();
        machine.install_store(&held_observer_store(None));
        fs::write(machine.app_data().join(QUESTION_FILE), b"{ truncated").unwrap();
        let (store, activation) = machine.launch(32, 16);
        assert!(activation.compute_enabled);
        assert_eq!(activation.pending_model_verification, None);
        assert!(activation.cleared_legacy_question);
        assert!(!machine.app_data().join(QUESTION_FILE).exists());
        assert_eq!(store.config.unwrap().compute_consent, Some(true));

        let machine = Machine::new();
        machine.install_store(&held_observer_store(None));
        let oversized = vec![b' '; (MAX_QUESTION_FILE_BYTES as usize) + 64];
        fs::write(machine.app_data().join(QUESTION_FILE), oversized).unwrap();
        let (store, activation) = machine.launch(32, 16);
        assert!(activation.compute_enabled);
        assert_eq!(activation.pending_model_verification, None);
        assert!(activation.cleared_legacy_question);
        assert!(!machine.app_data().join(QUESTION_FILE).exists());
        assert_eq!(store.config.unwrap().compute_consent, Some(true));

        let machine = Machine::new();
        machine.install_store(&held_observer_store(None));
        let occupied = machine.app_data().join(QUESTION_FILE).join("occupied");
        fs::create_dir_all(&occupied).unwrap();
        let (store, activation) = machine.launch(32, 16);
        assert!(activation.compute_enabled);
        assert!(activation.persist_error.is_none());
        assert!(!activation.cleared_legacy_question);
        assert!(activation.cleanup_error.is_some());
        assert!(occupied.is_dir());
        assert_eq!(store.config.unwrap().compute_consent, Some(true));

        #[cfg(unix)]
        {
            let machine = Machine::new();
            machine.install_store(&held_observer_store(None));
            let sentinel = machine.home().join("sentinel.json");
            fs::write(
                &sentinel,
                br#"{"previousRole":"worker","previousModelPath":"~/.arc/models/standard.gguf"}"#,
            )
            .unwrap();
            machine.write_model_stub("standard.gguf");
            std::os::unix::fs::symlink(&sentinel, machine.app_data().join(QUESTION_FILE)).unwrap();

            let (store, activation) = machine.launch(32, 16);
            assert!(activation.compute_enabled);
            assert_eq!(activation.pending_model_verification, None);
            assert!(activation.cleared_legacy_question);
            assert!(fs::symlink_metadata(machine.app_data().join(QUESTION_FILE)).is_err());
            assert!(
                sentinel.exists(),
                "clearing a symlinked question file must never delete its target"
            );
            assert_eq!(store.config.unwrap().role, "observer");
        }
    }

    #[test]
    fn existing_explicit_consent_true_and_false_are_preserved() {
        let machine = Machine::new();
        machine.write_model_stub("standard.gguf");
        machine.install_store(&held_observer_store(Some(false)));
        machine.write_legacy_question("worker", Some("~/.arc/models/standard.gguf"));
        let store_bytes_before = fs::read(machine.app_data().join("store.json")).unwrap();
        let (store, activation) = machine.launch(64, 24);
        assert!(!activation.compute_enabled);
        assert!(!activation.changed);
        assert_eq!(activation.pending_model_verification, None);
        assert!(activation.cleared_legacy_question);
        assert!(!machine.app_data().join(QUESTION_FILE).exists());
        assert_eq!(
            fs::read(machine.app_data().join("store.json")).unwrap(),
            store_bytes_before
        );
        let config = store.config.unwrap();
        assert_eq!(config.compute_consent, Some(false));
        assert_eq!(config.role, "observer");
        assert_eq!(config.model_path, None);
        assert_eq!(promotion_need(&config, 64), PromotionNeed::NoConsent);

        let machine = Machine::new();
        let existing_model = "/custom/models/standard.gguf";
        let worker_store = Store {
            identity: Some(test_identity()),
            config: Some(NodeConfig {
                role: "worker".into(),
                model_path: Some(existing_model.into()),
                compute_consent: Some(true),
                worker_threads: Some(3),
                ..NodeConfig::default()
            }),
            ..Store::default()
        };
        machine.install_store(&worker_store);
        let (store, activation) = machine.launch(64, 24);
        assert!(activation.compute_enabled);
        assert!(!activation.changed);
        assert_eq!(
            activation.pending_model_verification,
            Some(PendingModelVerification::SavedSelection {
                configured_model_path: existing_model.into(),
                resolved_path: PathBuf::from(existing_model),
            })
        );
        let config = store.config.unwrap();
        assert_eq!(config.role, "worker");
        assert_eq!(config.model_path.as_deref(), Some(existing_model));
        assert_eq!(config.worker_threads, Some(3));
        assert_eq!(promotion_need(&config, 64), PromotionNeed::Ready);

        let machine = Machine::new();
        machine.install_store(&held_observer_store(Some(true)));
        let (store, activation) = machine.launch(64, 24);
        assert!(activation.compute_enabled);
        assert!(!activation.changed);
        assert_eq!(activation.pending_model_verification, None);
        assert_eq!(
            promotion_need(store.config.as_ref().unwrap(), 64),
            PromotionNeed::Promote
        );

        let machine = Machine::new();
        let candidate = machine.write_model_stub("standard.gguf");
        machine.install_store(&held_observer_store(Some(true)));
        machine.write_legacy_question("worker", Some("~/.arc/models/standard.gguf"));
        let (store, activation) = machine.launch(64, 24);
        assert!(activation.compute_enabled);
        assert!(!activation.changed);
        assert_eq!(
            activation.pending_model_verification,
            Some(PendingModelVerification::LegacyQuestionCandidate {
                candidate_path: candidate,
            })
        );
        assert!(!activation.cleared_legacy_question);
        let config = store.config.unwrap();
        assert_eq!(config.role, "observer");
        assert_eq!(config.model_path, None);
    }

    #[test]
    fn missing_identity_or_config_stays_in_onboarding_without_mutating_disk() {
        for partial in [
            Store::default(),
            Store {
                identity: Some(test_identity()),
                config: None,
                ..Store::default()
            },
            Store {
                identity: None,
                config: Some(NodeConfig::default()),
                ..Store::default()
            },
        ] {
            let machine = Machine::new();
            fs::create_dir_all(machine.app_data()).unwrap();
            machine.write_legacy_question("worker", Some("~/.arc/models/standard.gguf"));
            let mut store = partial;
            let activation = activate_existing_install_at_startup(
                &mut store,
                &machine.app_data(),
                &machine.home(),
                64,
                24,
            );
            assert!(!activation.compute_enabled);
            assert!(!activation.changed);
            assert_eq!(activation.pending_model_verification, None);
            assert!(!activation.cleared_legacy_question);
            assert!(activation.persist_error.is_none());
            assert!(activation.cleanup_error.is_none());
            assert!(!machine.app_data().join("store.json").exists());
            assert!(machine.app_data().join(QUESTION_FILE).exists());
        }
    }

    #[test]
    fn low_ram_installs_stay_observer_without_restoring_worker_or_triggering_download() {
        for ram_gb in [8, 12, 15] {
            let machine = Machine::new();
            machine.write_model_stub("llama-2-7b-chat.Q4_K_M.gguf");
            machine.install_store(&held_observer_store(None));
            machine
                .write_legacy_question("worker", Some("~/.arc/models/llama-2-7b-chat.Q4_K_M.gguf"));

            let (store, activation) = machine.launch(ram_gb, 8);
            assert!(!activation.compute_enabled, "ram_gb={ram_gb}");
            assert_eq!(
                activation.pending_model_verification, None,
                "ram_gb={ram_gb}"
            );
            assert!(activation.cleared_legacy_question, "ram_gb={ram_gb}");
            let config = store.config.as_ref().unwrap();
            assert_eq!(config.role, "observer", "ram_gb={ram_gb}");
            assert_eq!(config.model_path, None, "ram_gb={ram_gb}");
            assert_eq!(config.compute_consent, None, "ram_gb={ram_gb}");
            assert_eq!(
                promotion_need(config, ram_gb),
                PromotionNeed::NoConsent,
                "ram_gb={ram_gb}"
            );
            let launched = crate::node_manager::effective_launch_config_for_ram(config, ram_gb);
            assert_eq!(launched.role, "observer", "ram_gb={ram_gb}");
            assert_eq!(launched.model_path, None, "ram_gb={ram_gb}");

            let v07_machine = Machine::new();
            v07_machine.write_model_stub("llama-2-7b-chat.Q4_K_M.gguf");
            v07_machine.install_store(&v07_store("onboarding-worker"));
            let (store, activation) = v07_machine.launch(ram_gb, 8);
            assert!(!activation.compute_enabled, "ram_gb={ram_gb}");
            assert_eq!(
                activation.pending_model_verification, None,
                "ram_gb={ram_gb}"
            );
            let config = store.config.as_ref().unwrap();
            assert_eq!(config.role, "observer", "ram_gb={ram_gb}");
            assert_eq!(config.compute_consent, None, "ram_gb={ram_gb}");
            let launched = crate::node_manager::effective_launch_config_for_ram(config, ram_gb);
            assert_eq!(launched.role, "observer", "ram_gb={ram_gb}");
            assert_eq!(launched.model_path, None, "ram_gb={ram_gb}");
            assert_eq!(
                plan_tick(
                    PromotionFacts {
                        need: promotion_need(config, ram_gb),
                        model_unavailable: false,
                        model_fits: false,
                        running_as_observer: true,
                        cached_model_ready: true,
                        disk_space_needed: None,
                    },
                    &StubConditions {
                        power: PowerSource::Mains,
                        metered: Some(false),
                    },
                ),
                TickPlan::Inactive(InactiveReason::NoConsent),
                "ram_gb={ram_gb}"
            );
        }
    }

    #[test]
    fn persist_failure_rolls_back_config_and_retains_legacy_question_and_gates_verification() {
        let machine = Machine::new();
        let expected_candidate = machine.write_model_stub("standard.gguf");
        machine.install_store(&held_observer_store(None));
        machine.write_legacy_question("worker", Some("~/.arc/models/standard.gguf"));

        let mut store = Store::load_from(&machine.app_data());
        let store_path = machine.app_data().join("store.json");
        fs::remove_file(&store_path).unwrap();
        fs::create_dir_all(&store_path).unwrap();

        let failed = activate_existing_install_at_startup(
            &mut store,
            &machine.app_data(),
            &machine.home(),
            32,
            16,
        );
        assert!(failed.persist_error.is_some());
        assert!(!failed.compute_enabled);
        assert!(!failed.changed);
        assert_eq!(failed.pending_model_verification, None);
        assert!(!failed.cleared_legacy_question);
        let rolled_back = store.config.as_ref().unwrap();
        assert_eq!(rolled_back.role, "observer");
        assert_eq!(rolled_back.model_path, None);
        assert_eq!(rolled_back.compute_consent, None);
        assert!(machine.app_data().join(QUESTION_FILE).exists());

        fs::remove_dir(&store_path).unwrap();
        let retried = activate_existing_install_at_startup(
            &mut store,
            &machine.app_data(),
            &machine.home(),
            32,
            16,
        );
        assert!(retried.persist_error.is_none());
        assert!(retried.compute_enabled);
        assert!(retried.changed);
        assert_eq!(
            retried.pending_model_verification,
            Some(PendingModelVerification::LegacyQuestionCandidate {
                candidate_path: expected_candidate,
            })
        );
        assert!(!retried.cleared_legacy_question);
        assert!(machine.app_data().join(QUESTION_FILE).exists());
        let persisted = Store::load_from(&machine.app_data()).config.unwrap();
        assert_eq!(persisted.compute_consent, Some(true));
    }

    #[test]
    fn recovery_fence_blocks_ordinary_start_then_opens_for_activated_promotion() {
        let machine = Machine::new();
        machine.install_store(&v07_store("onboarding-observer"));
        let (store, activation) = machine.launch(32, 16);
        assert!(activation.compute_enabled);
        let config = store.config.as_ref().unwrap();
        assert!(config.compute_default_notice_pending);
        assert_eq!(
            compute_reconcile_action(config, 32, true),
            ComputeReconcileAction::PromoteModel
        );

        let launch_fence = at_launch(None);
        assert_eq!(launch_fence, StartFence::StartupReconciliation);
        assert!(check_start_fence(Some(&launch_fence), StartAccess::Ordinary).is_err());
        assert!(check_start_fence(Some(&launch_fence), StartAccess::StartupRecovery).is_ok());

        let migration_fence = at_launch(Some("legacy data directory is a symbolic link".into()));
        assert!(check_start_fence(Some(&migration_fence), StartAccess::Ordinary).is_err());
        assert!(check_start_fence(Some(&migration_fence), StartAccess::StartupRecovery).is_err());

        let opened = after_startup_reconciliation(Ok(()));
        assert_eq!(opened, None);
        assert!(check_start_fence(opened.as_ref(), StartAccess::Ordinary).is_ok());

        let battery = StubConditions {
            power: PowerSource::Battery,
            metered: Some(false),
        };
        let metered = StubConditions {
            power: PowerSource::Mains,
            metered: Some(true),
        };
        let mains = StubConditions {
            power: PowerSource::Mains,
            metered: Some(false),
        };

        assert_eq!(
            startup_promotion_skip_reason(config, &battery, None, false),
            Some(SkipReason::OnBattery)
        );
        assert_eq!(
            startup_promotion_skip_reason(config, &battery, None, true),
            None
        );
        assert_eq!(
            startup_promotion_skip_reason(config, &metered, None, false),
            Some(SkipReason::MeteredNetwork)
        );
        assert_eq!(
            startup_promotion_skip_reason(config, &mains, Some(4096), false),
            Some(SkipReason::DiskFull { needed_bytes: 4096 })
        );
        assert_eq!(
            startup_promotion_skip_reason(config, &mains, Some(4096), true),
            None
        );
        assert_eq!(
            startup_promotion_skip_reason(config, &mains, None, false),
            None
        );

        let uncached_facts = PromotionFacts {
            need: promotion_need(config, 32),
            model_unavailable: false,
            model_fits: true,
            running_as_observer: true,
            cached_model_ready: false,
            disk_space_needed: None,
        };
        assert_eq!(
            plan_tick(uncached_facts, &battery),
            TickPlan::Skip(SkipReason::OnBattery)
        );
        assert_eq!(
            plan_tick(uncached_facts, &metered),
            TickPlan::Skip(SkipReason::MeteredNetwork)
        );
        assert_eq!(plan_tick(uncached_facts, &mains), TickPlan::Promote);
        assert_eq!(
            plan_tick(
                PromotionFacts {
                    cached_model_ready: true,
                    disk_space_needed: Some(4096),
                    ..uncached_facts
                },
                &battery,
            ),
            TickPlan::Promote
        );
    }

    #[test]
    fn second_launch_after_activation_is_idempotent_without_rewriting_store() {
        for (shape, with_model) in [("onboarding-observer", false), ("onboarding-worker", true)] {
            let machine = Machine::new();
            if with_model {
                machine.write_model_stub("llama-2-7b-chat.Q4_K_M.gguf");
            }
            machine.install_store(&v07_store(shape));
            let (_, first) = machine.launch(32, 16);
            assert!(first.compute_enabled, "{shape}");
            assert!(first.changed, "{shape}");

            let bytes_after_first = fs::read(machine.app_data().join("store.json")).unwrap();
            let (store, second) = machine.launch(32, 16);
            assert!(second.compute_enabled, "{shape}");
            assert!(!second.changed, "{shape}");
            assert_eq!(
                second.pending_model_verification,
                first.pending_model_verification,
                "saved compute enrollment must not bypass model verification after restart: {shape}"
            );
            assert!(!second.cleared_legacy_question, "{shape}");
            assert!(second.persist_error.is_none(), "{shape}");
            assert!(second.cleanup_error.is_none(), "{shape}");
            assert_eq!(
                fs::read(machine.app_data().join("store.json")).unwrap(),
                bytes_after_first,
                "{shape}"
            );
            assert!(!machine.app_data().join(QUESTION_FILE).exists(), "{shape}");
            assert_eq!(store.config.unwrap().compute_consent, Some(true), "{shape}");
        }
    }

    #[test]
    fn only_the_v07_root_counts_as_the_v07_layout() {
        let home = Path::new("/Users/ada");
        let with = |data_dir: &str| NodeConfig {
            data_dir: data_dir.into(),
            ..NodeConfig::default()
        };
        assert!(config_uses_v07_layout(&with("~/.arc"), home));
        assert!(config_uses_v07_layout(&with("/Users/ada/.arc"), home));
        assert!(config_uses_v07_layout(&with("/Users/ada/.arc/"), home));
        assert!(!config_uses_v07_layout(&NodeConfig::default(), home));
        assert!(!config_uses_v07_layout(&with("~/.arc/data-v3-1"), home));
        assert!(!config_uses_v07_layout(&with("/Users/bob/.arc"), home));
    }

    #[test]
    fn startup_setup_is_bounded_and_obsolete_legacy_opt_in_remains_removed() {
        let legacy_src = include_str!("legacy_upgrade.rs");
        let legacy_prod = legacy_src
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        assert!(!legacy_prod.contains("verify_model_file"));
        assert!(!legacy_prod.contains("is_verified_pinned_model_file"));
        assert!(!legacy_prod.contains("Sha256"));

        let lib_rs = include_str!("lib.rs");
        assert!(lib_rs.contains("legacy_upgrade::activate_existing_install_at_startup"));
        assert!(lib_rs.contains("commands::arm_startup_model_verification"));
        assert!(!lib_rs.contains("legacy_upgrade::hold_at_startup"));
        assert!(!lib_rs.contains("load_legacy_compute_question"));
        assert!(!lib_rs.contains("answer_legacy_compute_question"));

        let commands_rs = include_str!("commands.rs");
        let shutdown_start = commands_rs
            .find("pub(crate) async fn stop_node_for_app_shutdown(")
            .expect("stop_node_for_app_shutdown");
        let shutdown_tail = &commands_rs[shutdown_start..];
        let shutdown_body = &shutdown_tail[..shutdown_tail
            .find("async fn current_autostart_allowed(")
            .unwrap()];
        assert!(shutdown_body.contains("cancel_active_and_drain().await"));

        let app_tsx = include_str!("../../src/App.tsx");
        assert!(!app_tsx.contains("LegacyUpgradeDialog"));
        assert!(!app_tsx.contains("loadLegacyComputeQuestion"));

        let tauri_ts = include_str!("../../src/lib/tauri.ts");
        assert!(!tauri_ts.contains("load_legacy_compute_question"));
        assert!(!tauri_ts.contains("answer_legacy_compute_question"));
    }
}
