use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::argv::{LegacyInvocation, LegacyKind};
use crate::exit;
use crate::hashing::sha256_file_with_progress;
use crate::layout::{Layout, write_atomic};
use crate::pins::Pins;

pub const MODEL_RECORD_SCHEMA: &str = "arc.legacy-bridge.compute-model.v1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compute {
    Off(String),
    On(PathBuf),
}

impl Compute {
    pub fn is_on(&self) -> bool {
        matches!(self, Compute::On(_))
    }

    pub fn describe(&self) -> String {
        match self {
            Compute::On(model) => format!("on, with the verified model {}", model.display()),
            Compute::Off(reason) => format!("off: {reason}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRecord {
    pub schema: String,
    pub path: String,
    pub size: u64,
    pub modified_unix_nanos: Option<u64>,
    pub sha256: String,
}

pub fn modified_nanos(metadata: &fs::Metadata) -> Option<u64> {
    let since_epoch = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since_epoch.as_nanos()).ok()
}

pub fn read_consent(layout: &Layout) -> Result<Option<bool>> {
    let path = layout.consent_file();
    match fs::read_to_string(&path) {
        Ok(text) => match text.trim() {
            "yes" => Ok(Some(true)),
            "no" => Ok(Some(false)),
            _ => Err(exit::refused(format!(
                "{} must contain exactly yes or no",
                path.display()
            ))),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WorkerModePreference {
    #[default]
    Auto,
    Shard,
    Full,
}

impl WorkerModePreference {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "shard" => Ok(Self::Shard),
            "full" => Ok(Self::Full),
            _ => Err(exit::usage(format!(
                "worker mode must be auto, shard, or full, not {value:?}"
            ))),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Shard => "shard",
            Self::Full => "full",
        }
    }
}

pub fn read_worker_mode(layout: &Layout) -> Result<WorkerModePreference> {
    let path = layout.worker_mode_file();
    match fs::symlink_metadata(&path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(exit::refused(format!(
                    "{} must be a regular file, not a link or directory",
                    path.display()
                )));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(WorkerModePreference::Auto);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()));
        }
    }
    let text =
        fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    match text.trim() {
        "auto" => Ok(WorkerModePreference::Auto),
        "shard" => Ok(WorkerModePreference::Shard),
        "full" => Ok(WorkerModePreference::Full),
        _ => Err(exit::refused(format!(
            "{} must contain exactly auto, shard, or full",
            path.display()
        ))),
    }
}

pub fn write_worker_mode(layout: &Layout, mode: WorkerModePreference) -> Result<()> {
    let contents = format!("{}\n", mode.label());
    write_atomic(&layout.worker_mode_file(), contents.as_bytes())
}

pub fn write_consent(layout: &Layout, yes: bool) -> Result<()> {
    let answer: &[u8] = if yes { b"yes\n" } else { b"no\n" };
    write_atomic(&layout.consent_file(), answer)
}

pub fn verified_model(layout: &Layout, pins: &Pins) -> Result<Option<PathBuf>> {
    let path = layout.model_record();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    let Ok(record) = serde_json::from_str::<ModelRecord>(&text) else {
        return Ok(None);
    };
    if record.schema != MODEL_RECORD_SCHEMA
        || record.sha256 != pins.model.sha256
        || record.size != pins.model.size
    {
        return Ok(None);
    }
    let model = PathBuf::from(&record.path);
    let Ok(metadata) = fs::symlink_metadata(&model) else {
        return Ok(None);
    };
    if metadata.file_type().is_symlink()
        || !metadata.file_type().is_file()
        || metadata.len() != record.size
        || modified_nanos(&metadata) != record.modified_unix_nanos
    {
        return Ok(None);
    }
    Ok(Some(model))
}

pub fn verify_and_record_model(
    layout: &Layout,
    pins: &Pins,
    model: &Path,
    progress: impl FnMut(u64),
) -> Result<()> {
    let caller_metadata =
        fs::symlink_metadata(model).with_context(|| format!("cannot read {}", model.display()))?;
    if caller_metadata.file_type().is_symlink() || !caller_metadata.file_type().is_file() {
        return Err(exit::refused(format!(
            "{} must be a regular file, not a symlink or directory",
            model.display()
        )));
    }
    let model = crate::layout::canonical_or_lexical(model);
    let metadata =
        fs::symlink_metadata(&model).with_context(|| format!("cannot read {}", model.display()))?;
    if metadata.file_type().is_symlink()
        || !metadata.file_type().is_file()
        || metadata.len() != pins.model.size
    {
        return Err(exit::refused(format!(
            "{} is not the {} ({} bytes) the network runs",
            model.display(),
            pins.model.file_name,
            pins.model.size
        )));
    }
    let digest = sha256_file_with_progress(&model, progress)
        .with_context(|| format!("cannot hash {}", model.display()))?;
    if digest != pins.model.sha256 {
        return Err(exit::refused(format!(
            "{} has SHA-256 {digest}, not the pinned {}",
            model.display(),
            pins.model.sha256
        )));
    }
    let record = ModelRecord {
        schema: MODEL_RECORD_SCHEMA.to_string(),
        path: model.to_string_lossy().into_owned(),
        size: metadata.len(),
        modified_unix_nanos: modified_nanos(&metadata),
        sha256: digest,
    };
    write_atomic(&layout.model_record(), &serde_json::to_vec_pretty(&record)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComputeEnrollment {
    DefaultEnrolled,
    ExplicitOptIn,
    ExplicitOptOut,
}

pub fn enrollment(layout: &Layout) -> Result<ComputeEnrollment> {
    match read_consent(layout)? {
        None => Ok(ComputeEnrollment::DefaultEnrolled),
        Some(true) => Ok(ComputeEnrollment::ExplicitOptIn),
        Some(false) => Ok(ComputeEnrollment::ExplicitOptOut),
    }
}

pub fn candidate_model_paths(
    layout: &Layout,
    invocation: &LegacyInvocation,
    pins: &Pins,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !candidates.contains(&path) {
            candidates.push(path);
        }
    };
    if let Some(model) = &invocation.model {
        push_unique(model.clone());
    }
    push_unique(layout.model_destination(&pins.model.file_name));
    push_unique(layout.root.join("models").join(&pins.model.file_name));
    push_unique(layout.root.join("models").join("standard.gguf"));
    push_unique(layout.root.join(&pins.model.file_name));
    candidates
}

pub fn should_auto_prepare(layout: &Layout, pins: &Pins, compute: &Compute) -> Result<bool> {
    if !pins.node_release.worker_names_privacy_safe || compute.is_on() {
        return Ok(false);
    }
    Ok(enrollment(layout)? != ComputeEnrollment::ExplicitOptOut)
}

pub fn decide(layout: &Layout, invocation: &LegacyInvocation, pins: &Pins) -> Result<Compute> {
    let _ = invocation;
    if !pins.node_release.worker_names_privacy_safe {
        return Ok(Compute::Off(format!(
            "arc-node {} would publish this computer's hostname when it registers, so community registration and compute stay off until a bridge release pins a privacy-safe build",
            pins.node_release.version
        )));
    }
    match enrollment(layout)? {
        ComputeEnrollment::ExplicitOptOut => Ok(Compute::Off(
            "the operator turned compute contribution off".to_string(),
        )),
        ComputeEnrollment::ExplicitOptIn => match verified_model(layout, pins)? {
            Some(model) => Ok(Compute::On(model)),
            None => Ok(Compute::Off(
                "consent is recorded and pinned model preparation is pending".to_string(),
            )),
        },
        ComputeEnrollment::DefaultEnrolled => match verified_model(layout, pins)? {
            Some(model) => Ok(Compute::On(model)),
            None => Ok(Compute::Off(
                "automatic compute activation is pending pinned model preparation".to_string(),
            )),
        },
    }
}

pub fn next_step(
    layout: &Layout,
    invocation: &LegacyInvocation,
    pins: &Pins,
    compute: &Compute,
) -> String {
    if !pins.node_release.worker_names_privacy_safe {
        return match invocation.kind {
            LegacyKind::Desktop => {
                "Nothing to do now: the next bridge release enables community registration, or update ARC Node via Settings > Check for updates > Install."
                    .to_string()
            }
            LegacyKind::Headless => {
                "Nothing to do now: the next bridge release enables community registration and automatic compute activation."
                    .to_string()
            }
        };
    }
    match (
        invocation.kind,
        compute,
        read_consent(layout).ok().flatten(),
    ) {
        (LegacyKind::Desktop, Compute::On(_), _) => format!(
            "Compute is on. To stop contributing: {} --legacy-bridge-compute off (or update ARC Node via Settings > Check for updates > Install), then restart the node.",
            layout.launcher.display()
        ),
        (LegacyKind::Headless, Compute::On(_), _) => format!(
            "Compute is on. To stop contributing: {} --legacy-bridge-compute off, then restart the node.",
            layout.launcher.display()
        ),
        (LegacyKind::Desktop, Compute::Off(_), Some(false)) => {
            let model = match &invocation.model {
                Some(model) => {
                    format!(" --model {}", model.display().to_string().trim_matches('"'))
                }
                None => " --download-model".to_string(),
            };
            format!(
                "Compute is off. To contribute compute: {} --legacy-bridge-compute on{model}, then restart the node, or update ARC Node via Settings > Check for updates > Install.",
                layout.launcher.display()
            )
        }
        (LegacyKind::Headless, Compute::Off(_), Some(false)) => {
            let model = match &invocation.model {
                Some(model) => {
                    format!(" --model {}", model.display().to_string().trim_matches('"'))
                }
                None => " --download-model".to_string(),
            };
            format!(
                "To contribute compute: {} --legacy-bridge-compute on{model}, then restart the node.",
                layout.launcher.display()
            )
        }
        (LegacyKind::Desktop, Compute::Off(_), _) => format!(
            "Automatic compute activation prepares the pinned model while serving as an observer. To opt out: {} --legacy-bridge-compute off, then restart the node. You can also update ARC Node via Settings > Check for updates > Install.",
            layout.launcher.display()
        ),
        (LegacyKind::Headless, Compute::Off(_), _) => format!(
            "Automatic compute activation prepares the pinned model while serving as an observer. To opt out: {} --legacy-bridge-compute off, then restart the node.",
            layout.launcher.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::test_support::{TempDir, fake_arc_dir};
    use crate::layout::{prepare, resolve};
    use std::net::SocketAddr;

    fn headless(temp: &TempDir, model: Option<PathBuf>) -> (Layout, LegacyInvocation) {
        let root = temp.path().join(".arc");
        let launcher = fake_arc_dir(&root);
        fs::create_dir_all(root.join("data")).unwrap();
        let invocation = LegacyInvocation {
            kind: if cfg!(windows) {
                LegacyKind::Desktop
            } else {
                LegacyKind::Headless
            },
            rpc: "0.0.0.0:9944".parse::<SocketAddr>().unwrap(),
            p2p_port: 9945,
            data_dir: if cfg!(windows) {
                root.clone()
            } else {
                root.join("data")
            },
            seeds_file: None,
            genesis: None,
            model,
            community_mode: true,
        };
        let layout = resolve(&launcher, &invocation, temp.path()).unwrap();
        prepare(&layout).unwrap();
        (layout, invocation)
    }

    fn privacy_safe_pins(model_body: &[u8]) -> Pins {
        let mut pins = Pins::embedded().unwrap();
        pins.node_release.worker_names_privacy_safe = true;
        pins.model.sha256 = crate::hashing::sha256_bytes(model_body);
        pins.model.size = model_body.len() as u64;
        pins
    }

    #[test]
    fn default_enrolled_desktop_and_headless_activate_with_verified_model_and_honor_opt_out() {
        let temp = TempDir::new("consent-default-enrolled");
        let model_body = b"pretend these are the exact pinned model bytes".to_vec();
        let model = temp.path().join("llama.gguf");
        fs::write(&model, &model_body).unwrap();
        let (layout, mut invocation) = headless(&temp, Some(model.clone()));
        invocation.kind = LegacyKind::Desktop;
        let pins = privacy_safe_pins(&model_body);

        let before_model = decide(&layout, &invocation, &pins).unwrap();
        assert!(!before_model.is_on());
        assert!(should_auto_prepare(&layout, &pins, &before_model).unwrap());
        assert_eq!(
            enrollment(&layout).unwrap(),
            ComputeEnrollment::DefaultEnrolled
        );

        verify_and_record_model(&layout, &pins, &model, |_| {}).unwrap();
        let activated = decide(&layout, &invocation, &pins).unwrap();
        assert!(activated.is_on());
        assert!(!should_auto_prepare(&layout, &pins, &activated).unwrap());
        assert!(
            !layout.consent_file().exists(),
            "default enrollment must keep missing consent distinguishable from explicit yes"
        );

        write_consent(&layout, false).unwrap();
        let opted_out = decide(&layout, &invocation, &pins).unwrap();
        assert!(!opted_out.is_on());
        assert!(!should_auto_prepare(&layout, &pins, &opted_out).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn headless_compute_activates_by_default_with_verified_model_and_honors_opt_out() {
        let temp = TempDir::new("consent-headless");
        let model_body = b"pretend these are the exact pinned model bytes".to_vec();
        let model = temp.path().join("llama.gguf");
        fs::write(&model, &model_body).unwrap();
        let (layout, invocation) = headless(&temp, Some(model.clone()));
        let pins = privacy_safe_pins(&model_body);

        let pending = decide(&layout, &invocation, &pins).unwrap();
        assert!(!pending.is_on(), "no verified model yet");
        assert!(should_auto_prepare(&layout, &pins, &pending).unwrap());

        verify_and_record_model(&layout, &pins, &model, |_| {}).unwrap();
        assert!(decide(&layout, &invocation, &pins).unwrap().is_on());

        let mut unsafe_pins = pins.clone();
        unsafe_pins.node_release.worker_names_privacy_safe = false;
        let unsafe_compute = decide(&layout, &invocation, &unsafe_pins).unwrap();
        assert!(!unsafe_compute.is_on());
        assert!(!should_auto_prepare(&layout, &unsafe_pins, &unsafe_compute).unwrap());

        write_consent(&layout, false).unwrap();
        let opted_out = decide(&layout, &invocation, &pins).unwrap();
        assert!(!opted_out.is_on());
        assert!(!should_auto_prepare(&layout, &pins, &opted_out).unwrap());

        write_consent(&layout, true).unwrap();
        assert!(decide(&layout, &invocation, &pins).unwrap().is_on());
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&model, b"other bytes with a different length").unwrap();
        let modified = decide(&layout, &invocation, &pins).unwrap();
        assert!(!modified.is_on());
        assert!(should_auto_prepare(&layout, &pins, &modified).unwrap());
    }

    #[test]
    fn candidate_model_paths_prefers_invocation_then_bridge_and_legacy_models() {
        let temp = TempDir::new("consent-candidates");
        let explicit = temp.path().join("explicit.gguf");
        let (layout, invocation) = headless(&temp, Some(explicit.clone()));
        let pins = privacy_safe_pins(b"model");
        let candidates = candidate_model_paths(&layout, &invocation, &pins);
        assert_eq!(candidates[0], explicit);
        assert_eq!(
            candidates[1],
            layout.model_destination(&pins.model.file_name)
        );
        assert_eq!(
            candidates[2],
            layout.root.join("models").join(&pins.model.file_name)
        );
        assert_eq!(
            candidates[3],
            layout.root.join("models").join("standard.gguf")
        );
        assert_eq!(candidates[4], layout.root.join(&pins.model.file_name));
    }

    #[cfg(unix)]
    #[test]
    fn a_wrong_model_is_never_recorded() {
        let temp = TempDir::new("consent-wrong-model");
        let model = temp.path().join("other.gguf");
        fs::write(&model, b"same length, different bytes!!").unwrap();
        let (layout, _) = headless(&temp, None);
        let pins = privacy_safe_pins(b"same length, different bytes??");
        let error = verify_and_record_model(&layout, &pins, &model, |_| {}).unwrap_err();
        assert_eq!(exit::code_for(&error), exit::EX_CONFIG);
        assert!(!layout.model_record().exists());
    }

    const V07_ARGV: &str = include_str!("../../../tests/legacy-bridge/fixtures/v07-argv.json");

    fn args_of(shape: &serde_json::Value) -> Vec<std::ffi::OsString> {
        shape["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| std::ffi::OsString::from(arg.as_str().unwrap()))
            .collect()
    }

    fn release_in(layout: &Layout) -> crate::release::VerifiedRelease {
        let dir = layout.releases_dir().join("pinned");
        crate::release::VerifiedRelease {
            node: dir.join("arc-node"),
            cli: dir.join("arc-cli"),
            genesis: dir.join("genesis.toml"),
            seeds: dir.join("testnet-seeds.txt"),
            dir,
        }
    }

    fn launch_args(
        layout: &Layout,
        invocation: &LegacyInvocation,
        pins: &Pins,
        compute: &Compute,
    ) -> Vec<String> {
        crate::launch::plan(layout, invocation, pins, &release_in(layout), compute)
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn every_released_v07_command_line_bridges_with_compute_off() {
        let fixture: serde_json::Value = serde_json::from_str(V07_ARGV).unwrap();
        let shapes = fixture["shapes"].as_array().unwrap();
        assert!(shapes.len() >= 19);
        let mut bridged = 0;
        for shape in shapes {
            let name = shape["name"].as_str().unwrap();
            let expect = &shape["expect"];
            let parsed = crate::argv::parse(&args_of(shape));
            if let Some(error) = expect["error"].as_str() {
                assert_eq!(format!("{:?}", parsed.unwrap_err()), error, "{name}");
                continue;
            }
            let parsed = parsed.unwrap_or_else(|error| panic!("{name}: {error}"));
            let kind = LegacyKind::from_label(expect["kind"].as_str().unwrap()).unwrap();
            assert_eq!(parsed.kind, kind, "{name}");
            assert_eq!(
                parsed.community_mode,
                expect["community_mode"].as_bool().unwrap(),
                "{name}"
            );
            assert_eq!(
                parsed.model.is_some(),
                expect["model"].as_bool().unwrap(),
                "{name}"
            );
            if expect["layout_refused"].as_bool() == Some(true) {
                let temp = TempDir::new("consent-v07-layout");
                let launcher = temp.path().join(shape["launcher"].as_str().unwrap());
                fs::create_dir_all(launcher.parent().unwrap()).unwrap();
                fs::write(&launcher, b"").unwrap();
                assert!(
                    crate::layout::resolve(&launcher, &parsed, temp.path()).is_err(),
                    "{name}"
                );
                continue;
            }
            if cfg!(windows) && kind == LegacyKind::Headless {
                continue;
            }

            let temp = TempDir::new("consent-v07-argv");
            let root = temp.path().join(".arc");
            let launcher = fake_arc_dir(&root);
            let data_dir = match kind {
                LegacyKind::Desktop => root.clone(),
                LegacyKind::Headless => root.join("data"),
            };
            fs::create_dir_all(&data_dir).unwrap();
            let invocation = LegacyInvocation { data_dir, ..parsed };
            let layout = resolve(&launcher, &invocation, temp.path()).unwrap();
            prepare(&layout).unwrap();
            let model_body = b"exact pinned model bytes".to_vec();
            let model = temp.path().join("pinned.gguf");
            fs::write(&model, &model_body).unwrap();

            let mut unsafe_pins = Pins::embedded().unwrap();
            unsafe_pins.node_release.worker_names_privacy_safe = false;
            for pins in [
                Pins::embedded().unwrap(),
                unsafe_pins,
                privacy_safe_pins(&model_body),
            ] {
                let compute = decide(&layout, &invocation, &pins).unwrap();
                assert!(!compute.is_on(), "{name}: {}", compute.describe());
                let args = launch_args(&layout, &invocation, &pins, &compute);
                for flag in ["--model", "--full-integer-worker"] {
                    assert!(!args.contains(&flag.to_string()), "{name}: {flag}");
                }
                let stake = args.iter().position(|arg| arg == "--stake").unwrap();
                assert_eq!(args[stake + 1], "0", "{name}");
                assert!(
                    !args.iter().any(|arg| arg.contains("validator-seed")),
                    "{name}"
                );
            }

            let pins = privacy_safe_pins(&model_body);
            assert!(
                !decide(&layout, &invocation, &pins).unwrap().is_on(),
                "{name}"
            );
            verify_and_record_model(&layout, &pins, &model, |_| {}).unwrap();
            let compute = decide(&layout, &invocation, &pins).unwrap();
            assert!(compute.is_on(), "{name}");
            let args = launch_args(&layout, &invocation, &pins, &compute);
            assert!(
                args.contains(&"--full-integer-worker".to_string()),
                "{name}"
            );
            write_consent(&layout, true).unwrap();
            assert!(
                decide(&layout, &invocation, &pins).unwrap().is_on(),
                "{name}"
            );
            write_consent(&layout, false).unwrap();
            assert!(
                !decide(&layout, &invocation, &pins).unwrap().is_on(),
                "{name}"
            );
            bridged += 1;
        }
        assert!(bridged >= if cfg!(windows) { 5 } else { 13 });
    }

    #[test]
    fn the_compute_hint_is_a_command_the_launcher_accepts() {
        let temp = TempDir::new("consent-hint");
        let quoted = PathBuf::from("\"/home/ops/.arc/model.gguf\"");
        let (layout, invocation) = headless(&temp, Some(quoted));
        if invocation.kind != LegacyKind::Headless {
            return;
        }
        let mut pins = Pins::embedded().unwrap();
        pins.node_release.worker_names_privacy_safe = true;
        let enrolled_hint = next_step(&layout, &invocation, &pins, &Compute::Off("none".into()));
        let opt_out_command = format!("{} --legacy-bridge-compute off,", layout.launcher.display());
        assert!(enrolled_hint.contains(&opt_out_command), "{enrolled_hint}");
        write_consent(&layout, false).unwrap();
        let hint = next_step(&layout, &invocation, &pins, &Compute::Off("none".into()));
        let command = format!(
            "{} --legacy-bridge-compute on --model /home/ops/.arc/model.gguf,",
            layout.launcher.display()
        );
        assert!(hint.contains(&command), "{hint}");
    }

    #[test]
    fn consent_file_must_be_yes_or_no() {
        let temp = TempDir::new("consent-file");
        let (layout, _) = headless(&temp, None);
        assert_eq!(read_consent(&layout).unwrap(), None);
        fs::write(layout.consent_file(), b"maybe\n").unwrap();
        assert!(read_consent(&layout).is_err());
        fs::write(layout.consent_file(), b"yes").unwrap();
        assert_eq!(read_consent(&layout).unwrap(), Some(true));
    }

    #[test]
    fn worker_mode_defaults_to_auto_round_trips_and_never_touches_consent() {
        let temp = TempDir::new("worker-mode");
        let (layout, _) = headless(&temp, None);
        let default_mode = read_worker_mode(&layout).unwrap();
        assert_eq!(default_mode, WorkerModePreference::Auto);

        for (raw, expected) in [
            ("auto", WorkerModePreference::Auto),
            ("shard", WorkerModePreference::Shard),
            ("full", WorkerModePreference::Full),
        ] {
            let parsed = WorkerModePreference::parse(raw).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.label(), raw);
            write_worker_mode(&layout, parsed).unwrap();
            assert_eq!(read_worker_mode(&layout).unwrap(), expected);
        }

        assert_eq!(read_consent(&layout).unwrap(), None);
        assert!(!layout.consent_file().exists());
        assert!(!layout.model_record().exists());

        let usage_error = WorkerModePreference::parse("partial").unwrap_err();
        assert_eq!(exit::code_for(&usage_error), exit::EX_USAGE);

        fs::write(layout.worker_mode_file(), b"partial\n").unwrap();
        let config_error = read_worker_mode(&layout).unwrap_err();
        assert_eq!(exit::code_for(&config_error), exit::EX_CONFIG);

        #[cfg(unix)]
        {
            let target = temp.path().join("other-mode");
            fs::write(&target, b"shard\n").unwrap();
            fs::remove_file(layout.worker_mode_file()).unwrap();
            std::os::unix::fs::symlink(&target, layout.worker_mode_file()).unwrap();
            let symlink_error = read_worker_mode(&layout).unwrap_err();
            assert_eq!(exit::code_for(&symlink_error), exit::EX_CONFIG);
        }
    }

    #[cfg(unix)]
    #[test]
    fn verify_and_record_model_refuses_symlink_before_canonicalization() {
        let temp = TempDir::new("consent-verify-symlink");
        let model_body = b"exact pinned model bytes for direct symlink test".to_vec();
        let real_model = temp.path().join("real.gguf");
        let link_model = temp.path().join("link.gguf");
        fs::write(&real_model, &model_body).unwrap();
        std::os::unix::fs::symlink(&real_model, &link_model).unwrap();
        let (layout, _) = headless(&temp, Some(link_model.clone()));
        let pins = privacy_safe_pins(&model_body);

        let symlink_error =
            verify_and_record_model(&layout, &pins, &link_model, |_| {}).unwrap_err();
        assert_eq!(exit::code_for(&symlink_error), exit::EX_CONFIG);
        assert!(!layout.model_record().exists());

        let dir_error = verify_and_record_model(&layout, &pins, temp.path(), |_| {}).unwrap_err();
        assert_eq!(exit::code_for(&dir_error), exit::EX_CONFIG);
        assert!(!layout.model_record().exists());

        verify_and_record_model(&layout, &pins, &real_model, |_| {}).unwrap();
        assert!(layout.model_record().exists());
        assert_eq!(
            verified_model(&layout, &pins).unwrap(),
            Some(crate::layout::canonical_or_lexical(&real_model))
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_recorded_model_is_rejected_for_auto_full_and_shard_roles() {
        let temp = TempDir::new("consent-symlink-model");
        let model_body = b"exact pinned model bytes for symlink test".to_vec();
        let recorded = temp.path().join("recorded.gguf");
        let target = temp.path().join("target.gguf");
        fs::write(&recorded, &model_body).unwrap();
        let (layout, invocation) = headless(&temp, Some(recorded.clone()));
        let pins = privacy_safe_pins(&model_body);

        write_consent(&layout, true).unwrap();
        verify_and_record_model(&layout, &pins, &recorded, |_| {}).unwrap();
        assert_eq!(
            decide(&layout, &invocation, &pins).unwrap(),
            Compute::On(crate::layout::canonical_or_lexical(&recorded))
        );

        fs::rename(&recorded, &target).unwrap();
        std::os::unix::fs::symlink(&target, &recorded).unwrap();

        assert_eq!(verified_model(&layout, &pins).unwrap(), None);
        let compute = decide(&layout, &invocation, &pins).unwrap();
        assert!(
            !compute.is_on(),
            "symlinked recorded model must never return Compute::On"
        );

        let mut log = crate::logging::Log::stderr_only();
        for mode in [
            WorkerModePreference::Auto,
            WorkerModePreference::Full,
            WorkerModePreference::Shard,
        ] {
            write_worker_mode(&layout, mode).unwrap();
            let role = crate::shard_policy::resolve_worker_role(
                &layout,
                &pins,
                Path::new("/nonexistent/arc-node"),
                &compute,
                &mut log,
            )
            .unwrap();
            assert!(
                matches!(role, crate::shard_policy::WorkerLaunchRole::Observer(_)),
                "mode {mode:?} must stay observer when verified_model rejects symlink"
            );
        }
    }
}
