use crate::app_shutdown::{
    decide_main_window_close, format_shutdown_failure_message, format_shutdown_panic_message,
    run_supervised_drain, AppShutdown, BeginShutdown, DrainResult, DrainTicket,
    ExitRequestDecision, ManagedNodeStopOutcome, ShutdownPhase, ShutdownStopError,
    WindowCloseAction, APP_CLOSING_ERROR, TAURI_RESTART_EXIT_CODE,
};
use crate::commands;
use crate::start_fence::{AppUpdateBoundary, StartFence};
use crate::startup_retry::LoopDirective;
use crate::types::{Identity, NodeConfig};
use crate::AppState;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

fn test_app_state() -> AppState {
    AppState {
        node: Arc::new(Mutex::new(crate::node_manager::NodeManager::new())),
        store: Arc::new(Mutex::new(crate::store::Store::default())),
        data_dir: Arc::new(Mutex::new(PathBuf::new())),
        http: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap(),
        tier1_routes: Arc::new(Mutex::new(HashMap::new())),
        community_receipt_routes: Arc::new(Mutex::new(HashMap::new())),
        community_chain_host: Arc::new(Mutex::new(None)),
        community_inference_write: Arc::new(Mutex::new(())),
        chain_host: Arc::new(Mutex::new(None)),
        wallet_write: Arc::new(Mutex::new(())),
        auto_update_requests: Arc::new(Mutex::new(None)),
        has_tray: Arc::new(AtomicBool::new(false)),
        data_migration_error: Arc::new(Mutex::new(None)),
        startup_retry_cancel: tokio::sync::watch::channel(()).0,
        startup_retry: Arc::new(crate::startup_retry::StartupRetryController::new()),
    }
}

fn configured_test_state() -> (tempfile::TempDir, PathBuf, PathBuf, String, AppState) {
    let temp = tempfile::tempdir().unwrap();
    let canonical_root = temp.path().canonicalize().unwrap();
    let app_data = canonical_root.join("app-data");
    let data = canonical_root.join("data-v3");
    arc_crypto::secret_file::secure_private_directory_tree(&app_data).unwrap();
    arc_crypto::secret_file::secure_private_directory_tree(&data).unwrap();
    let configured = data.to_string_lossy().into_owned();
    let state = test_app_state();
    *state.data_dir.try_lock().unwrap() = app_data.clone();
    {
        let mut store = state.store.try_lock().unwrap();
        store.config = Some(NodeConfig {
            data_dir: configured.clone(),
            auto_start: true,
            auto_update: true,
            auto_install_updates: true,
            ..NodeConfig::default()
        });
        store.identity = Some(Identity {
            address: format!("0x{}", "11".repeat(32)),
            public_key: format!("0x{}", "22".repeat(32)),
            seed_phrase: "app shutdown regression seed phrase".into(),
            created_at: 1_758_000_000,
        });
        store.save_to(&app_data).unwrap();
    }
    state
        .node
        .try_lock()
        .unwrap()
        .configure_managed_data_dir(&configured)
        .unwrap();
    (temp, app_data, data, configured, state)
}

#[test]
fn normal_exit_prevents_until_drain_finishes_then_permits_final_exit() {
    let shutdown = AppShutdown::new();
    assert_eq!(shutdown.phase(), ShutdownPhase::Running);
    assert!(!shutdown.is_shutdown_active());
    assert_eq!(shutdown.status_error(), None);

    let ticket = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    assert_eq!(
        ticket,
        DrainTicket {
            exit_code: 0,
            attempt: 1,
        }
    );
    assert!(shutdown.is_shutdown_active());
    assert_eq!(shutdown.status_error().as_deref(), Some(APP_CLOSING_ERROR));
    assert_eq!(
        shutdown.on_exit_requested(Some(0), false),
        ExitRequestDecision::PreventWhileDraining { attempt: 1 }
    );

    assert!(shutdown.complete_drain_success(ticket));
    assert_eq!(
        shutdown.phase(),
        ShutdownPhase::ReadyToExit { exit_code: 0 }
    );
    assert_eq!(
        shutdown.on_exit_requested(Some(0), false),
        ExitRequestDecision::AllowReadyExit
    );
    assert_eq!(
        shutdown.begin_shutdown(0),
        BeginShutdown::AlreadyReadyToExit { exit_code: 0 }
    );
}

#[test]
fn repeated_and_concurrent_quit_requests_collapse_into_one_drain() {
    let shutdown = AppShutdown::new();
    let first = match shutdown.begin_shutdown(0) {
        BeginShutdown::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    assert_eq!(first.attempt, 1);
    assert_eq!(
        shutdown.begin_shutdown(0),
        BeginShutdown::AlreadyDraining { attempt: 1 }
    );
    assert_eq!(
        shutdown.on_exit_requested(None, false),
        ExitRequestDecision::PreventWhileDraining { attempt: 1 }
    );
    assert_eq!(
        shutdown.on_exit_requested(Some(0), false),
        ExitRequestDecision::PreventWhileDraining { attempt: 1 }
    );

    let raced = AppShutdown::new();
    let threads = 16usize;
    let barrier = Arc::new(Barrier::new(threads));
    let started = Arc::new(AtomicUsize::new(0));
    let collapsed = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(threads);
    for index in 0..threads {
        let shutdown = raced.clone();
        let barrier = Arc::clone(&barrier);
        let started = Arc::clone(&started);
        let collapsed = Arc::clone(&collapsed);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            if index % 2 == 0 {
                match shutdown.begin_shutdown(0) {
                    BeginShutdown::StartDrain(ticket) => {
                        assert_eq!(ticket.attempt, 1);
                        started.fetch_add(1, Ordering::SeqCst);
                    }
                    BeginShutdown::AlreadyDraining { attempt: 1 } => {
                        collapsed.fetch_add(1, Ordering::SeqCst);
                    }
                    other => panic!("unexpected begin_shutdown outcome: {other:?}"),
                }
            } else {
                match shutdown.on_exit_requested(None, false) {
                    ExitRequestDecision::StartDrain(ticket) => {
                        assert_eq!(ticket.attempt, 1);
                        started.fetch_add(1, Ordering::SeqCst);
                    }
                    ExitRequestDecision::PreventWhileDraining { attempt: 1 } => {
                        collapsed.fetch_add(1, Ordering::SeqCst);
                    }
                    other => panic!("unexpected on_exit_requested outcome: {other:?}"),
                }
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert_eq!(collapsed.load(Ordering::SeqCst), threads - 1);
}

#[test]
fn tray_hide_and_no_tray_close_decisions_remain_distinct() {
    assert_eq!(
        decide_main_window_close(true),
        WindowCloseAction::HideToTray
    );
    assert_eq!(
        decide_main_window_close(false),
        WindowCloseAction::RequestAppShutdown
    );
}

#[test]
fn startup_failure_allows_immediate_exit_before_any_child_exists() {
    let shutdown = AppShutdown::new();
    assert_eq!(
        shutdown.on_exit_requested(Some(1), true),
        ExitRequestDecision::AllowStartupFailureExit
    );
    assert_eq!(shutdown.phase(), ShutdownPhase::Running);
    assert!(!shutdown.is_shutdown_active());
}

#[tokio::test]
async fn updater_restart_code_is_allowed_without_looping_and_supersedes_active_drain() {
    let shutdown = AppShutdown::new();
    assert_eq!(
        shutdown.on_exit_requested(Some(TAURI_RESTART_EXIT_CODE), false),
        ExitRequestDecision::AllowUpdaterRestart
    );
    assert_eq!(shutdown.phase(), ShutdownPhase::UpdaterRestart);
    assert_eq!(
        shutdown.begin_shutdown(0),
        BeginShutdown::UpdaterRestartInProgress
    );
    assert_eq!(
        shutdown.on_exit_requested(Some(TAURI_RESTART_EXIT_CODE), false),
        ExitRequestDecision::AllowUpdaterRestart
    );

    let racing = AppShutdown::new();
    let ticket = match racing.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let stop_entered = Arc::clone(&entered);
    let stop_release = Arc::clone(&release);
    let exited = Arc::new(AtomicUsize::new(0));
    let failed = Arc::new(AtomicUsize::new(0));
    let exit_counter = Arc::clone(&exited);
    let fail_counter = Arc::clone(&failed);
    let drain_state = racing.clone();
    let task = tokio::spawn(async move {
        run_supervised_drain(
            drain_state,
            ticket,
            async move {
                stop_entered.notify_one();
                stop_release.notified().await;
                Ok(ManagedNodeStopOutcome::StoppedCleanly)
            },
            || async { false },
            || {},
            move |_| {
                exit_counter.fetch_add(1, Ordering::SeqCst);
            },
            move |_| {
                fail_counter.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
    });

    entered.notified().await;
    assert_eq!(
        racing.on_exit_requested(Some(TAURI_RESTART_EXIT_CODE), false),
        ExitRequestDecision::AllowUpdaterRestart
    );
    release.notify_one();
    assert_eq!(task.await.unwrap(), DrainResult::Superseded);
    assert_eq!(exited.load(Ordering::SeqCst), 0);
    assert_eq!(failed.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stop_failure_surfaces_redacted_error_blocks_exit_and_allows_retry() {
    let shutdown = AppShutdown::new();
    let home = crate::paths::home_dir();
    let raw_detail = format!(
        "failed to confirm clean shutdown at {}/arc-secret/data",
        home.display()
    );
    let formatted = format_shutdown_failure_message(&raw_detail, true);
    assert!(formatted.contains("still running"), "{formatted}");
    assert!(formatted.contains("Retry Quit ARC Node"), "{formatted}");
    let home_text = home.display().to_string();
    if home_text.len() > 1 && home_text != "~" {
        assert!(
            !formatted.contains(&home_text),
            "home directory leaked in shutdown error: {formatted}"
        );
    }

    let ticket1 = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let exits = Arc::new(StdMutex::new(Vec::<i32>::new()));
    let failures = Arc::new(StdMutex::new(Vec::<String>::new()));
    let awake_disabled = Arc::new(AtomicUsize::new(0));

    let exit_log = Arc::clone(&exits);
    let failure_log = Arc::clone(&failures);
    let awake_log = Arc::clone(&awake_disabled);
    let raw_for_stop = raw_detail.clone();
    let first = run_supervised_drain(
        shutdown.clone(),
        ticket1,
        async move {
            Err(ShutdownStopError {
                detail: raw_for_stop,
                child_still_running: true,
            })
        },
        || async { true },
        move || {
            awake_log.fetch_add(1, Ordering::SeqCst);
        },
        move |code| exit_log.lock().unwrap().push(code),
        move |msg| failure_log.lock().unwrap().push(msg.to_owned()),
    )
    .await;

    match first {
        DrainResult::Failed {
            error,
            child_still_running,
        } => {
            assert!(child_still_running);
            assert!(error.contains("still running"), "{error}");
            assert_eq!(shutdown.status_error().as_deref(), Some(error.as_str()));
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(exits.lock().unwrap().is_empty());
    assert_eq!(failures.lock().unwrap().len(), 1);
    assert_eq!(awake_disabled.load(Ordering::SeqCst), 1);
    assert!(shutdown.is_shutdown_active());

    let ticket2 = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected retry StartDrain, got {other:?}"),
    };
    assert_eq!(ticket2.attempt, 2);

    let exit_log = Arc::clone(&exits);
    let failure_log = Arc::clone(&failures);
    let awake_log = Arc::clone(&awake_disabled);
    let second = run_supervised_drain(
        shutdown.clone(),
        ticket2,
        async { Ok(ManagedNodeStopOutcome::StoppedCleanly) },
        || async { false },
        move || {
            awake_log.fetch_add(1, Ordering::SeqCst);
        },
        move |code| exit_log.lock().unwrap().push(code),
        move |msg| failure_log.lock().unwrap().push(msg.to_owned()),
    )
    .await;

    assert_eq!(
        second,
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::StoppedCleanly,
        }
    );
    assert_eq!(*exits.lock().unwrap(), vec![0]);
    assert_eq!(failures.lock().unwrap().len(), 1);
    assert_eq!(awake_disabled.load(Ordering::SeqCst), 2);
    assert_eq!(
        shutdown.on_exit_requested(Some(0), false),
        ExitRequestDecision::AllowReadyExit
    );
}

#[tokio::test]
async fn drain_task_panic_preserves_live_child_ownership_and_allows_retry() {
    let (_temp, _app_data, _data, _configured, state) = configured_test_state();
    let state = Arc::new(state);
    state.node.lock().await.attach_live_child_for_test();
    let live_pid = state.node.lock().await.pid().expect("live test child pid");

    let shutdown = AppShutdown::new();
    let ticket = match shutdown.begin_shutdown(0) {
        BeginShutdown::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let exits = Arc::new(StdMutex::new(Vec::<i32>::new()));
    let failures = Arc::new(StdMutex::new(Vec::<String>::new()));

    let awake_disabled = AtomicBool::new(false);
    let panic_state = Arc::clone(&state);
    let alive_state = Arc::clone(&state);
    let exit_log = Arc::clone(&exits);
    let failure_log = Arc::clone(&failures);
    let result = run_supervised_drain(
        shutdown.clone(),
        ticket,
        async move {
            let _node = panic_state.node.lock().await;
            panic!("synthetic drain panic /Users/secret/private-path");
        },
        move || async move { alive_state.node.lock().await.is_running() },
        || awake_disabled.store(true, Ordering::SeqCst),
        move |code| exit_log.lock().unwrap().push(code),
        move |msg| failure_log.lock().unwrap().push(msg.to_owned()),
    )
    .await;

    match result {
        DrainResult::Failed {
            error,
            child_still_running,
        } => {
            assert!(child_still_running);
            assert_eq!(error, format_shutdown_panic_message(true));
            assert!(!error.contains("/Users/secret/private-path"));
        }
        other => panic!("expected Failed on panic, got {other:?}"),
    }
    assert!(awake_disabled.load(Ordering::SeqCst));
    assert!(exits.lock().unwrap().is_empty());
    assert_eq!(failures.lock().unwrap().len(), 1);
    assert_eq!(state.node.lock().await.pid(), Some(live_pid));
    assert!(state.node.lock().await.is_running());

    state.node.lock().await.kill_test_child().await;
    let retry_ticket = match shutdown.begin_shutdown(0) {
        BeginShutdown::StartDrain(ticket) => ticket,
        other => panic!("expected retry StartDrain, got {other:?}"),
    };
    assert_eq!(retry_ticket.attempt, 2);
    let retry_state = Arc::clone(&state);
    let exit_log = Arc::clone(&exits);
    let retry = run_supervised_drain(
        shutdown.clone(),
        retry_ticket,
        async move { commands::stop_node_for_app_shutdown(&retry_state).await },
        || async { false },
        || {},
        move |code| exit_log.lock().unwrap().push(code),
        |_| {},
    )
    .await;
    assert_eq!(
        retry,
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::StoppedCleanly,
        }
    );
    assert_eq!(*exits.lock().unwrap(), vec![0]);
}

#[tokio::test]
async fn live_owned_child_stop_failure_retains_ownership_and_fences_until_retry_succeeds() {
    let (_temp, _app_data, _data, configured, state) = configured_test_state();
    let state = Arc::new(state);
    {
        let mut node = state.node.lock().await;
        node.retain_lifecycle_lock_for_test(&configured);
        node.attach_live_child_for_test();
    }
    let live_pid = state.node.lock().await.pid().expect("live test child pid");
    assert!(
        crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err(),
        "owner lifecycle lock must be held while the child is owned"
    );

    let shutdown = AppShutdown::new();
    let ticket1 = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let exits = Arc::new(StdMutex::new(Vec::<i32>::new()));
    let failures = Arc::new(StdMutex::new(Vec::<String>::new()));

    let stop_state = Arc::clone(&state);
    let alive_state = Arc::clone(&state);
    let exit_log = Arc::clone(&exits);
    let failure_log = Arc::clone(&failures);
    let attempt1 = run_supervised_drain(
        shutdown.clone(),
        ticket1,
        async move { commands::stop_node_for_app_shutdown(&stop_state).await },
        move || async move { alive_state.node.lock().await.is_running() },
        || {},
        move |code| exit_log.lock().unwrap().push(code),
        move |msg| failure_log.lock().unwrap().push(msg.to_owned()),
    )
    .await;

    match attempt1 {
        DrainResult::Failed {
            error,
            child_still_running,
        } => {
            assert!(child_still_running);
            assert!(error.contains("still running"), "{error}");
            assert!(
                error.contains("private durable shutdown control"),
                "{error}"
            );
        }
        other => panic!("expected Failed when child lacks shutdown control, got {other:?}"),
    }
    assert!(exits.lock().unwrap().is_empty());
    assert_eq!(failures.lock().unwrap().len(), 1);
    assert_eq!(state.node.lock().await.pid(), Some(live_pid));
    assert!(state.node.lock().await.is_running());
    assert!(
        crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err(),
        "failed stop must retain the managed lifecycle lock while child stays alive"
    );

    state.node.lock().await.kill_test_child().await;
    let ticket2 = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected retry StartDrain, got {other:?}"),
    };
    assert_eq!(ticket2.attempt, 2);
    let stop_state = Arc::clone(&state);
    let exit_log = Arc::clone(&exits);
    let attempt2 = run_supervised_drain(
        shutdown.clone(),
        ticket2,
        async move { commands::stop_node_for_app_shutdown(&stop_state).await },
        || async { false },
        || {},
        move |code| exit_log.lock().unwrap().push(code),
        |_| {},
    )
    .await;
    assert_eq!(
        attempt2,
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::StoppedCleanly,
        }
    );
    assert_eq!(*exits.lock().unwrap(), vec![0]);
    assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());
}

#[tokio::test]
async fn other_desktop_owned_node_is_never_stopped_on_quit() {
    let (_temp_a, _app_a, _data_a, configured_a, state_a) = configured_test_state();
    let other_owner_lock_a =
        crate::node_manager::acquire_managed_lifecycle_lock(&configured_a).unwrap();
    *state_a.data_migration_error.lock().await = Some(StartFence::OtherDesktop);

    let outcome_a = commands::stop_node_for_app_shutdown(&state_a)
        .await
        .unwrap();
    assert_eq!(outcome_a, ManagedNodeStopOutcome::SkippedOtherDesktopOwner);
    assert!(
        crate::node_manager::probe_existing_managed_lifecycle_owner(&configured_a).is_err(),
        "other desktop owner lock must remain held"
    );
    drop(other_owner_lock_a);

    let (_temp_b, _app_b, _data_b, configured_b, state_b) = configured_test_state();
    let other_owner_lock_b =
        crate::node_manager::acquire_managed_lifecycle_lock(&configured_b).unwrap();
    let outcome_b = commands::stop_node_for_app_shutdown(&state_b)
        .await
        .unwrap();
    assert_eq!(outcome_b, ManagedNodeStopOutcome::SkippedOtherDesktopOwner);
    assert!(
        crate::node_manager::probe_existing_managed_lifecycle_owner(&configured_b).is_err(),
        "idle contention fallback must leave other desktop owner lock untouched"
    );
    drop(other_owner_lock_b);
}

#[tokio::test]
async fn quit_preserves_active_updater_lifecycle_fence_without_trapping_or_aborting() {
    let (_temp, _app_data, _data, configured, state) = configured_test_state();
    let state = Arc::new(state);
    commands::prepare_update_relaunch_inner(&state, AppUpdateBoundary::Ordinary)
        .await
        .unwrap();
    commands::begin_update_handoff_inner(&state).await.unwrap();
    assert!(state
        .node
        .lock()
        .await
        .refuse_start_during_update()
        .is_err());
    assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err());

    let shutdown = AppShutdown::new();
    let ticket = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let exited = Arc::new(StdMutex::new(Vec::<i32>::new()));
    let exit_log = Arc::clone(&exited);
    let stop_state = Arc::clone(&state);
    let result = run_supervised_drain(
        shutdown.clone(),
        ticket,
        async move { commands::stop_node_for_app_shutdown(&stop_state).await },
        || async { false },
        || {},
        move |code| exit_log.lock().unwrap().push(code),
        |error| panic!("unexpected failure while updater holds fence: {error}"),
    )
    .await;

    assert_eq!(
        result,
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::PreservedUpdaterFence,
        }
    );
    assert_eq!(*exited.lock().unwrap(), vec![0]);
    assert!(state
        .node
        .lock()
        .await
        .refuse_start_during_update()
        .is_err());
    assert!(
        crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err(),
        "updater lifecycle lock must remain held until app exit"
    );
    assert_eq!(
        shutdown.on_exit_requested(Some(0), false),
        ExitRequestDecision::AllowReadyExit
    );
}

#[tokio::test]
async fn already_idle_with_unproven_receipt_exits_without_deleting_fence_or_claiming_ack() {
    let (_temp, _app_data, data, configured, state) = configured_test_state();
    let state = Arc::new(state);
    let control_dir = data.join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    arc_crypto::secret_file::secure_private_directory_tree(&control_dir).unwrap();
    let fake_exe = data.parent().unwrap().join("fake-exe");
    let fake_genesis = data.parent().unwrap().join("fake-genesis.toml");
    std::fs::write(&fake_exe, b"exe").unwrap();
    std::fs::write(&fake_genesis, b"chain_id = 1\n").unwrap();
    let token = [0x33u8; 32];
    arc_crypto::secret_file::arm_desktop_shutdown_receipt(&data, &token, &fake_exe, &fake_genesis)
        .unwrap();
    assert!(crate::node_manager::managed_shutdown_recovery_required(&configured).unwrap());

    let shutdown = AppShutdown::new();
    let ticket = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let exited = Arc::new(StdMutex::new(Vec::<i32>::new()));
    let exit_log = Arc::clone(&exited);
    let stop_state = Arc::clone(&state);
    let result = run_supervised_drain(
        shutdown.clone(),
        ticket,
        async move { commands::stop_node_for_app_shutdown(&stop_state).await },
        || async { false },
        || {},
        move |code| exit_log.lock().unwrap().push(code),
        |error| panic!("already-idle unproven receipt should exit without failing: {error}"),
    )
    .await;

    match result {
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::AlreadyIdleWithUnprovenReceipt { detail },
        } => {
            assert!(
                detail.contains("durability recovery is unresolved"),
                "{detail}"
            );
        }
        other => panic!("expected AlreadyIdleWithUnprovenReceipt, got {other:?}"),
    }
    assert_eq!(*exited.lock().unwrap(), vec![0]);
    assert!(
        crate::node_manager::managed_shutdown_recovery_required(&configured).unwrap(),
        "shutdown-unproven recovery fence must stay armed"
    );
    assert!(arc_crypto::secret_file::desktop_shutdown_receipt_exists(&data).unwrap());
    assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());

    let logs = state.node.lock().await.logs_snapshot(20).await;
    assert!(
        logs.iter().any(
            |entry| entry.level == "warn" && entry.message.contains("no clean acknowledgement")
        ),
        "expected explicit warning log preserving unproven receipt: {logs:?}"
    );
}

#[tokio::test]
async fn shutdown_cancels_startup_before_node_guard_and_fences_launches_settings_and_status() {
    let (_temp, _app_data, _data, configured, state) = configured_test_state();
    let state = Arc::new(state);
    let expected_address = state
        .store
        .lock()
        .await
        .identity
        .as_ref()
        .unwrap()
        .address
        .clone();
    let mut guard = state.arm_startup_retry().unwrap();
    let cancel_watch = state.startup_retry_cancel.subscribe();
    let held_node = state.node.lock().await;

    let shutdown = AppShutdown::new();
    let _ticket = match shutdown.begin_shutdown(0) {
        BeginShutdown::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };

    let stop_state = Arc::clone(&state);
    let mut stop_task =
        tokio::spawn(async move { commands::stop_node_for_app_shutdown(&stop_state).await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while !cancel_watch.has_changed().unwrap_or(true) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("stop_node_for_app_shutdown must cancel startup retry before awaiting state.node");

    assert_eq!(guard.wait_until_running().await, LoopDirective::Cancel);
    assert!(state.arm_startup_retry().is_none());
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut stop_task)
            .await
            .is_err(),
        "stop task must still be waiting on state.node lock"
    );

    let fresh_watch = state.startup_retry_cancel.subscribe();
    let launch_err = commands::ensure_launch_permitted(&fresh_watch, shutdown.status_error())
        .expect_err("closing must refuse fresh launch");
    assert_eq!(launch_err.to_string(), APP_CLOSING_ERROR);

    let launched = Arc::new(AtomicUsize::new(0));
    let launched_counter = Arc::clone(&launched);
    let config_err = commands::with_current_launch_config_checked(
        &state.store,
        &fresh_watch,
        || shutdown.status_error(),
        &configured,
        &expected_address,
        |_cfg| async move {
            launched_counter.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    )
    .await
    .expect_err("closing must block launch config boundary");
    assert_eq!(config_err.to_string(), APP_CLOSING_ERROR);
    assert_eq!(launched.load(Ordering::SeqCst), 0);

    assert_eq!(
        commands::require_settings_owner_with_closing(&state, shutdown.is_shutdown_active())
            .await
            .unwrap_err(),
        APP_CLOSING_ERROR
    );

    let block = tokio::time::timeout(
        Duration::from_millis(100),
        commands::start_block_with_shutdown(&state, shutdown.status_error()),
    )
    .await
    .expect("start_block_with_shutdown must not wait on state.node");
    assert_eq!(block.as_deref(), Some(APP_CLOSING_ERROR));

    let status = tokio::time::timeout(
        Duration::from_millis(100),
        commands::node_status_with_shutdown_error(&state, shutdown.status_error()),
    )
    .await
    .expect("node_status_with_shutdown_error must not wait on state.node")
    .unwrap();
    assert!(!status.running);
    assert_eq!(status.last_error.as_deref(), Some(APP_CLOSING_ERROR));

    drop(held_node);
    let stop_outcome = stop_task.await.unwrap().unwrap();
    assert_eq!(stop_outcome, ManagedNodeStopOutcome::StoppedCleanly);
}

#[cfg(unix)]
#[tokio::test]
async fn native_exit_requested_drains_real_managed_child_and_consumes_clean_shutdown_ack() {
    use std::io::Read as _;
    use std::net::{TcpListener, UdpSocket};
    use std::os::unix::fs::PermissionsExt as _;

    let (_temp, _app_data, data, configured, state) = configured_test_state();
    let state = Arc::new(state);
    let root = data.parent().unwrap().to_path_buf();
    let control_dir = data.join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let network_dir = data.join(".arc-desktop-network");
    arc_crypto::secret_file::secure_private_directory_tree(&control_dir).unwrap();
    arc_crypto::secret_file::secure_private_directory_tree(&network_dir).unwrap();

    let stable_seeds = network_dir.join("testnet-seeds.txt");
    let stable_genesis = network_dir.join("genesis.toml");
    arc_crypto::secret_file::durably_replace_private(&stable_seeds, b"127.0.0.1:4001\n").unwrap();
    arc_crypto::secret_file::durably_replace_private(&stable_genesis, b"chain_id = 1\n").unwrap();
    let stable_genesis = stable_genesis.canonicalize().unwrap();
    let stable_seeds = stable_seeds.canonicalize().unwrap();

    let validator_key = root.join("validator.key");
    arc_crypto::secret_file::durably_replace_private(&validator_key, b"test-validator-key\n")
        .unwrap();

    let request_file = control_dir.join("request");
    let ack_ready = root.join("ack-ready");
    let marker = root.join("saw-request");
    let fake_node = root.join("fake-arc-node.sh");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then\n  printf '%s\\n' \"--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery --threads --prevent-sleep-during-jobs\"\n  exit 0\nfi\ntrap '' TERM\nwhile [ ! -f '{}' ]; do sleep 0.01; done\nprintf graceful > '{}'\nwhile [ ! -f '{}' ]; do sleep 0.01; done\nexit 0\n",
        request_file.display(),
        marker.display(),
        ack_ready.display(),
    );
    std::fs::write(&fake_node, script).unwrap();
    std::fs::set_permissions(&fake_node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let fake_node = fake_node.canonicalize().unwrap();

    let token = [0x42u8; 32];
    let token_file = control_dir.join(crate::node_manager::DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
    arc_crypto::secret_file::durably_publish_new_private(
        &token_file,
        format!("{}\n", hex::encode(token)).as_bytes(),
    )
    .unwrap();

    let identity_file =
        control_dir.join(crate::node_manager::DESKTOP_EXECUTABLE_IDENTITY_FILE_NAME);
    let identity_payload = format!(
        "arc.desktop.executable-path.v1\npath_utf8_hex={}\n",
        hex::encode(fake_node.to_str().unwrap().as_bytes())
    );
    arc_crypto::secret_file::durably_replace_private(&identity_file, identity_payload.as_bytes())
        .unwrap();

    arc_crypto::secret_file::arm_desktop_shutdown_receipt(
        &data,
        &token,
        &fake_node,
        &stable_genesis,
    )
    .unwrap();

    let rpc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let rpc_port = rpc_listener.local_addr().unwrap().port();
    drop(rpc_listener);
    let p2p_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let p2p_port = p2p_socket.local_addr().unwrap().port();
    drop(p2p_socket);

    let config = NodeConfig {
        data_dir: configured.clone(),
        rpc_port,
        p2p_port,
        role: "observer".into(),
        model_path: None,
        ..NodeConfig::default()
    };
    let resources = crate::node_manager::TestnetResources {
        seeds_file: Some(stable_seeds),
        genesis_file: Some(stable_genesis.clone()),
    };
    let lifecycle_lock = crate::node_manager::acquire_managed_lifecycle_lock(&configured).unwrap();
    state
        .node
        .lock()
        .await
        .start(&config, &validator_key, &resources, lifecycle_lock)
        .await
        .unwrap();
    assert!(state.node.lock().await.is_running());
    assert!(crate::node_manager::managed_shutdown_recovery_required(&configured).unwrap());

    let ack_request = request_file.clone();
    let ack_data = data.clone();
    let ack_exe = fake_node.clone();
    let ack_genesis = stable_genesis.clone();
    let ack_ready_signal = ack_ready.clone();
    let ack_task = tokio::spawn(async move {
        for _ in 0..1_000 {
            if let Ok(mut file) = arc_crypto::secret_file::open_private(&ack_request) {
                let mut content = String::new();
                if file.read_to_string(&mut content).is_ok() {
                    if let Some(nonce_hex) =
                        content.lines().find_map(|line| line.strip_prefix("nonce="))
                    {
                        let decoded = hex::decode(nonce_hex.trim()).unwrap();
                        let nonce: [u8; 32] = decoded.try_into().unwrap();
                        arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
                            &ack_data,
                            &token,
                            &nonce,
                            &ack_exe,
                            &ack_genesis,
                        )
                        .unwrap();
                        std::fs::write(&ack_ready_signal, b"ready").unwrap();
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("authenticated desktop shutdown request was never published");
    });

    let shutdown = AppShutdown::new();
    let ticket = match shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain on native ExitRequested, got {other:?}"),
    };
    assert_eq!(
        shutdown.on_exit_requested(None, false),
        ExitRequestDecision::PreventWhileDraining { attempt: 1 }
    );
    assert_eq!(
        shutdown.begin_shutdown(0),
        BeginShutdown::AlreadyDraining { attempt: 1 }
    );

    let exited = Arc::new(StdMutex::new(Vec::<i32>::new()));
    let exit_log = Arc::clone(&exited);
    let stop_state = Arc::clone(&state);
    let alive_state = Arc::clone(&state);
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        run_supervised_drain(
            shutdown.clone(),
            ticket,
            async move { commands::stop_node_for_app_shutdown(&stop_state).await },
            move || async move { alive_state.node.lock().await.is_running() },
            || {},
            move |code| exit_log.lock().unwrap().push(code),
            |error| panic!("unexpected clean quit failure: {error}"),
        ),
    )
    .await;

    if outcome.is_err() {
        ack_task.abort();
        state.node.lock().await.kill_test_child().await;
        panic!("clean native quit drain timed out");
    }
    let result = outcome.unwrap();
    ack_task.await.unwrap();

    assert_eq!(
        result,
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::StoppedCleanly,
        }
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "graceful");
    assert_eq!(*exited.lock().unwrap(), vec![0]);
    assert!(!state.node.lock().await.is_running());
    assert!(state.node.lock().await.pid().is_none());
    assert!(
        !crate::node_manager::managed_shutdown_recovery_required(&configured).unwrap(),
        "clean native quit must verify and consume the clean shutdown ACK"
    );
    assert!(!arc_crypto::secret_file::desktop_shutdown_receipt_exists(&data).unwrap());
    assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());
    assert_eq!(
        shutdown.on_exit_requested(Some(0), false),
        ExitRequestDecision::AllowReadyExit
    );
}

#[test]
fn desktop_exit_entrypoints_share_central_per_app_shutdown_boundary() {
    let lib_source = include_str!("lib.rs");
    let tray_source = include_str!("tray.rs");
    let instance_source = include_str!("desktop_instance.rs");

    assert!(lib_source.contains("tauri::RunEvent::ExitRequested { code, api, .. }"));
    assert!(lib_source.contains("app_shutdown::on_exit_requested(app, code)"));
    assert!(lib_source.contains("api.prevent_exit();"));
    assert!(lib_source.contains(".manage(app_shutdown::AppShutdown::new())"));
    assert!(lib_source.contains("app_shutdown::decide_main_window_close(tray_present)"));
    assert!(lib_source.contains("app_shutdown::request_shutdown(window.app_handle(), 0);"));

    assert!(tray_source.contains("crate::app_shutdown::request_shutdown(app, 0);"));
    assert!(!tray_source.contains("let _ = crate::commands::stop_node_inner"));
    assert!(!lib_source.contains("let _ = node.stop().await;"));

    assert!(!instance_source.contains("static CLOSING"));
    assert!(!instance_source.contains("pub fn begin_closing("));
}

#[derive(Clone, Copy)]
enum TestShutdownTarget {
    Draining,
    Failed,
    ReadyToExit,
}

fn enter_shutdown_target(shutdown: &AppShutdown, target: TestShutdownTarget) -> String {
    let ticket = match shutdown.begin_shutdown(0) {
        BeginShutdown::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    match target {
        TestShutdownTarget::Draining => {
            assert_eq!(
                shutdown.phase(),
                ShutdownPhase::Draining {
                    exit_code: 0,
                    attempt: ticket.attempt,
                }
            );
            APP_CLOSING_ERROR.to_owned()
        }
        TestShutdownTarget::Failed => {
            let reason = "simulated managed-node drain failure".to_owned();
            assert!(shutdown.complete_drain_failure(ticket, reason.clone()));
            assert_eq!(
                shutdown.phase(),
                ShutdownPhase::Failed {
                    attempt: ticket.attempt,
                    error: reason.clone(),
                }
            );
            reason
        }
        TestShutdownTarget::ReadyToExit => {
            assert!(shutdown.complete_drain_success(ticket));
            assert_eq!(
                shutdown.phase(),
                ShutdownPhase::ReadyToExit { exit_code: 0 }
            );
            APP_CLOSING_ERROR.to_owned()
        }
    }
}

#[tokio::test]
async fn queued_prepare_update_relaunch_aborts_without_fence_after_shutdown_phase_change() {
    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, _data, configured, state) = configured_test_state();
        let mut guard = state.arm_startup_retry().unwrap();
        let shutdown = AppShutdown::new();
        let held_node = state.node.lock().await;

        let mut prepare = Box::pin(commands::prepare_update_relaunch_with_shutdown(
            &state,
            AppUpdateBoundary::Ordinary,
            || shutdown.status_error(),
        ));
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(prepare.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert!(state.startup_retry_active());

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);

        let error = prepare.await.unwrap_err();
        assert_eq!(error, expected_error);
        assert!(state.node.lock().await.refuse_start_during_update().is_ok());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());
        assert!(state.startup_retry_active());
        assert_eq!(guard.wait_until_running().await, LoopDirective::Run);
        drop(guard);
    }
}

#[tokio::test]
async fn queued_try_prepare_auto_update_relaunch_aborts_without_fence_after_shutdown_phase_change()
{
    use crate::auto_update::PrepareResult;

    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, _data, configured, state) = configured_test_state();
        state.store.lock().await.config.as_mut().unwrap().auto_start = false;
        let shutdown = AppShutdown::new();
        let held_node = state.node.lock().await;
        let held_requests = state.auto_update_requests.lock().await;

        let mut queued_requests = Box::pin(
            commands::try_prepare_auto_update_relaunch_with_policy_and_shutdown(
                &state,
                AppUpdateBoundary::Ordinary,
                true,
                || shutdown.status_error(),
            ),
        );
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(queued_requests.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);
        drop(held_requests);

        let result = queued_requests.await.unwrap();
        assert_eq!(
            result,
            PrepareResult::Busy {
                reason: expected_error,
                active_jobs: 0,
            }
        );
        assert!(state.auto_update_requests.lock().await.is_none());
        assert!(state.community_inference_write.try_lock().is_ok());
        assert!(state.wallet_write.try_lock().is_ok());
        assert!(state.node.lock().await.refuse_start_during_update().is_ok());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());
    }

    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, _data, configured, state) = configured_test_state();
        state.store.lock().await.config.as_mut().unwrap().auto_start = false;
        let shutdown = AppShutdown::new();
        let held_node = state.node.lock().await;
        let held_store = state.store.lock().await;

        let mut queued_store = Box::pin(
            commands::try_prepare_auto_update_relaunch_with_policy_and_shutdown(
                &state,
                AppUpdateBoundary::Ordinary,
                true,
                || shutdown.status_error(),
            ),
        );
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(queued_store.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);
        drop(held_store);

        let result = queued_store.await.unwrap();
        assert_eq!(
            result,
            PrepareResult::Busy {
                reason: expected_error,
                active_jobs: 0,
            }
        );
        assert!(state.auto_update_requests.lock().await.is_none());
        assert!(state.community_inference_write.try_lock().is_ok());
        assert!(state.wallet_write.try_lock().is_ok());
        assert!(state.node.lock().await.refuse_start_during_update().is_ok());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());
    }

    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, _data, configured, state) = configured_test_state();
        state.store.lock().await.config.as_mut().unwrap().auto_start = false;
        let shutdown = AppShutdown::new();
        let triggered = Arc::new(StdMutex::new(None::<String>));
        let result = commands::try_prepare_auto_update_relaunch_with_policy_and_shutdown(
            &state,
            AppUpdateBoundary::Ordinary,
            true,
            || {
                if state.node.try_lock().is_err() && !shutdown.is_shutdown_active() {
                    let reason = enter_shutdown_target(&shutdown, target);
                    *triggered.lock().unwrap() = Some(reason);
                }
                shutdown.status_error()
            },
        )
        .await
        .unwrap();

        let expected_error = triggered
            .lock()
            .unwrap()
            .clone()
            .expect("shutdown hook must trigger after acquiring state.node");
        assert_eq!(
            result,
            PrepareResult::Busy {
                reason: expected_error,
                active_jobs: 0,
            }
        );
        assert!(state.auto_update_requests.lock().await.is_none());
        assert!(state.community_inference_write.try_lock().is_ok());
        assert!(state.wallet_write.try_lock().is_ok());
        assert!(state.node.lock().await.refuse_start_during_update().is_ok());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_ok());
    }
}

#[tokio::test]
async fn queued_begin_update_handoff_aborts_without_committing_handoff_after_shutdown_phase_change()
{
    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, _data, configured, state) = configured_test_state();
        let mut guard = state.arm_startup_retry().unwrap();
        commands::prepare_update_relaunch_inner(&state, AppUpdateBoundary::Ordinary)
            .await
            .unwrap();
        assert!(!state.startup_retry_active());

        let shutdown = AppShutdown::new();
        let held_node = state.node.lock().await;
        let mut handoff = Box::pin(commands::begin_update_handoff_with_shutdown(&state, || {
            shutdown.status_error()
        }));
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(handoff.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);

        let error = handoff.await.unwrap_err();
        assert_eq!(error, expected_error);
        assert!(state
            .node
            .lock()
            .await
            .refuse_start_during_update()
            .is_err());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err());

        commands::abort_update_relaunch_inner(&state).await.unwrap();
        assert!(state.startup_retry_active());
        assert_eq!(guard.wait_until_running().await, LoopDirective::Run);
        drop(guard);
    }
}

#[tokio::test]
async fn queued_abort_update_relaunch_preserves_fence_and_retry_after_shutdown() {
    use crate::auto_update::PrepareResult;

    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, _data, configured, state) = configured_test_state();
        let _guard = state.arm_startup_retry().unwrap();
        let prepared = commands::try_prepare_auto_update_relaunch_with_policy_and_shutdown(
            &state,
            AppUpdateBoundary::Ordinary,
            true,
            || None,
        )
        .await
        .unwrap();
        assert_eq!(prepared, PrepareResult::Prepared);
        assert!(state.auto_update_requests.lock().await.is_some());
        assert!(!state.startup_retry_active());

        let shutdown = AppShutdown::new();
        let held_node = state.node.lock().await;
        let mut abort = Box::pin(commands::abort_update_relaunch_with_shutdown(
            &state,
            || shutdown.status_error(),
        ));
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(abort.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);

        let error = abort.await.unwrap_err();
        assert_eq!(error, expected_error);
        assert!(state.auto_update_requests.lock().await.is_some());
        assert!(state.community_inference_write.try_lock().is_err());
        assert!(state.wallet_write.try_lock().is_err());
        assert!(state
            .node
            .lock()
            .await
            .refuse_start_during_update()
            .is_err());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err());
        assert!(!state.startup_retry_active());
        assert!(state.node.lock().await.pid().is_none());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn queued_abort_update_relaunch_keeps_restart_plan_after_ready_to_exit() {
    use std::io::Read as _;
    use std::net::{TcpListener, UdpSocket};
    use std::os::unix::fs::PermissionsExt as _;

    let (_temp, _app_data, data, configured, state) = configured_test_state();
    let state = Arc::new(state);
    let root = data.parent().unwrap().to_path_buf();
    let control_dir = data.join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let network_dir = data.join(".arc-desktop-network");
    arc_crypto::secret_file::secure_private_directory_tree(&control_dir).unwrap();
    arc_crypto::secret_file::secure_private_directory_tree(&network_dir).unwrap();

    let stable_seeds = network_dir.join("testnet-seeds.txt");
    let stable_genesis = network_dir.join("genesis.toml");
    arc_crypto::secret_file::durably_replace_private(&stable_seeds, b"127.0.0.1:4001\n").unwrap();
    arc_crypto::secret_file::durably_replace_private(&stable_genesis, b"chain_id = 1\n").unwrap();
    let stable_genesis = stable_genesis.canonicalize().unwrap();
    let stable_seeds = stable_seeds.canonicalize().unwrap();

    let validator_key = root.join("validator.key");
    arc_crypto::secret_file::durably_replace_private(&validator_key, b"test-validator-key\n")
        .unwrap();

    let request_file = control_dir.join("request");
    let ack_ready = root.join("ack-ready");
    let spawn_log = root.join("spawn-log");
    let fake_node = root.join("fake-arc-node-abort.sh");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then\n  printf '%s\\n' \"--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery --threads --prevent-sleep-during-jobs\"\n  exit 0\nfi\nprintf x >> '{}'\ntrap '' TERM\nwhile [ ! -f '{}' ]; do sleep 0.01; done\nwhile [ ! -f '{}' ]; do sleep 0.01; done\nexit 0\n",
        spawn_log.display(),
        request_file.display(),
        ack_ready.display(),
    );
    std::fs::write(&fake_node, script).unwrap();
    std::fs::set_permissions(&fake_node, std::fs::Permissions::from_mode(0o755)).unwrap();
    let fake_node = fake_node.canonicalize().unwrap();

    let token = [0x47u8; 32];
    let token_file = control_dir.join(crate::node_manager::DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
    arc_crypto::secret_file::durably_publish_new_private(
        &token_file,
        format!("{}\n", hex::encode(token)).as_bytes(),
    )
    .unwrap();

    let identity_file =
        control_dir.join(crate::node_manager::DESKTOP_EXECUTABLE_IDENTITY_FILE_NAME);
    let identity_payload = format!(
        "arc.desktop.executable-path.v1\npath_utf8_hex={}\n",
        hex::encode(fake_node.to_str().unwrap().as_bytes())
    );
    arc_crypto::secret_file::durably_replace_private(&identity_file, identity_payload.as_bytes())
        .unwrap();

    arc_crypto::secret_file::arm_desktop_shutdown_receipt(
        &data,
        &token,
        &fake_node,
        &stable_genesis,
    )
    .unwrap();

    let rpc_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let rpc_port = rpc_listener.local_addr().unwrap().port();
    drop(rpc_listener);
    let p2p_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let p2p_port = p2p_socket.local_addr().unwrap().port();
    drop(p2p_socket);

    let config = NodeConfig {
        data_dir: configured.clone(),
        rpc_port,
        p2p_port,
        role: "observer".into(),
        model_path: None,
        ..NodeConfig::default()
    };
    let resources = crate::node_manager::TestnetResources {
        seeds_file: Some(stable_seeds),
        genesis_file: Some(stable_genesis.clone()),
    };
    let lifecycle_lock = crate::node_manager::acquire_managed_lifecycle_lock(&configured).unwrap();
    state
        .node
        .lock()
        .await
        .start(&config, &validator_key, &resources, lifecycle_lock)
        .await
        .unwrap();

    let saw_first_spawn = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if std::fs::read_to_string(&spawn_log)
                .map(|text| text == "x")
                .unwrap_or(false)
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or(false);
    if !saw_first_spawn {
        state.node.lock().await.kill_test_child().await;
        panic!("initial fake managed node never recorded its spawn");
    }

    let ack_request = request_file.clone();
    let ack_data = data.clone();
    let ack_exe = fake_node.clone();
    let ack_genesis = stable_genesis.clone();
    let ack_ready_signal = ack_ready.clone();
    let ack_task = tokio::spawn(async move {
        for _ in 0..1_000 {
            if let Ok(mut file) = arc_crypto::secret_file::open_private(&ack_request) {
                let mut content = String::new();
                if file.read_to_string(&mut content).is_ok() {
                    if let Some(nonce_hex) =
                        content.lines().find_map(|line| line.strip_prefix("nonce="))
                    {
                        let decoded = hex::decode(nonce_hex.trim()).unwrap();
                        let nonce: [u8; 32] = decoded.try_into().unwrap();
                        arc_crypto::secret_file::acknowledge_desktop_shutdown_receipt(
                            &ack_data,
                            &token,
                            &nonce,
                            &ack_exe,
                            &ack_genesis,
                        )
                        .unwrap();
                        std::fs::write(&ack_ready_signal, b"ready").unwrap();
                        return;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("authenticated desktop shutdown request was never published during update prepare");
    });

    let prepared = tokio::time::timeout(
        Duration::from_secs(15),
        commands::prepare_update_relaunch_inner(&state, AppUpdateBoundary::Ordinary),
    )
    .await;
    if prepared.is_err() {
        ack_task.abort();
        state.node.lock().await.kill_test_child().await;
        panic!("prepare_update_relaunch_inner timed out");
    }
    prepared.unwrap().unwrap();
    ack_task.await.unwrap();

    assert!(state.node.lock().await.pid().is_none());
    assert!(!arc_crypto::secret_file::desktop_shutdown_receipt_exists(&data).unwrap());
    assert_eq!(std::fs::read_to_string(&spawn_log).unwrap(), "x");

    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let shutdown = AppShutdown::new();
        let held_node = state.node.lock().await;
        let mut abort = Box::pin(commands::abort_update_relaunch_with_shutdown(
            &state,
            || shutdown.status_error(),
        ));
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(abort.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);

        let error = abort.await.unwrap_err();
        assert_eq!(error, expected_error);
        assert!(state.node.lock().await.pid().is_none());
        assert_eq!(std::fs::read_to_string(&spawn_log).unwrap(), "x");
        assert!(!arc_crypto::secret_file::desktop_shutdown_receipt_exists(&data).unwrap());
        assert!(state
            .node
            .lock()
            .await
            .refuse_start_during_update()
            .is_err());
        assert!(crate::node_manager::probe_existing_managed_lifecycle_owner(&configured).is_err());
    }

    let drain_shutdown = AppShutdown::new();
    let drain_ticket = match drain_shutdown.on_exit_requested(None, false) {
        ExitRequestDecision::StartDrain(ticket) => ticket,
        other => panic!("expected StartDrain, got {other:?}"),
    };
    let stop_state = Arc::clone(&state);
    let drain_outcome = run_supervised_drain(
        drain_shutdown,
        drain_ticket,
        async move { commands::stop_node_for_app_shutdown(&stop_state).await },
        || async { false },
        || {},
        |_| {},
        |error| panic!("unexpected drain failure while updater holds fence: {error}"),
    )
    .await;
    assert_eq!(
        drain_outcome,
        DrainResult::ReadyToExit {
            exit_code: 0,
            outcome: ManagedNodeStopOutcome::PreservedUpdaterFence,
        }
    );
    assert!(state.node.lock().await.pid().is_none());
    assert_eq!(std::fs::read_to_string(&spawn_log).unwrap(), "x");
    assert!(!arc_crypto::secret_file::desktop_shutdown_receipt_exists(&data).unwrap());

    let _ = std::fs::remove_file(&request_file);
    let _ = std::fs::remove_file(&ack_ready);
    commands::abort_update_relaunch_inner(&state).await.unwrap();
    let respawned_pid = state.node.lock().await.pid();
    let receipt_rearmed = arc_crypto::secret_file::desktop_shutdown_receipt_exists(&data).unwrap();
    let saw_second_spawn = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if std::fs::read_to_string(&spawn_log)
                .map(|text| text == "xx")
                .unwrap_or(false)
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or(false);
    state.node.lock().await.kill_test_child().await;
    assert!(respawned_pid.is_some());
    assert!(receipt_rearmed);
    assert!(saw_second_spawn);
}

#[tokio::test]
async fn queued_reconcile_previous_managed_node_does_not_rename_data_after_closing() {
    for target in [
        TestShutdownTarget::Draining,
        TestShutdownTarget::Failed,
        TestShutdownTarget::ReadyToExit,
    ] {
        let (_temp, _app_data, data, configured, state) = configured_test_state();
        let control_dir = data.join(arc_crypto::secret_file::DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
        arc_crypto::secret_file::secure_private_directory_tree(&control_dir).unwrap();
        let token_file = control_dir.join(crate::node_manager::DESKTOP_SHUTDOWN_TOKEN_FILE_NAME);
        arc_crypto::secret_file::durably_publish_new_private(
            &token_file,
            format!("{}\n", hex::encode([0x55u8; 32])).as_bytes(),
        )
        .unwrap();
        let sentinel = data.join("state.wal");
        std::fs::write(&sentinel, b"previous-install-wal").unwrap();
        let config = NodeConfig {
            data_dir: configured.clone(),
            ..NodeConfig::default()
        };

        let shutdown = AppShutdown::new();
        let legacy_resources_called = Arc::new(AtomicBool::new(false));
        let called_flag = Arc::clone(&legacy_resources_called);
        let held_node = state.node.lock().await;
        let mut reconcile = Box::pin(crate::reconcile_previous_managed_node_before_recovery(
            &state,
            &config,
            true,
            None,
            None,
            move || {
                called_flag.store(true, Ordering::SeqCst);
                crate::node_manager::TestnetResources::default()
            },
            || shutdown.status_error(),
        ));
        std::future::poll_fn(|context| {
            assert!(std::future::Future::poll(reconcile.as_mut(), context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;

        let expected_error = enter_shutdown_target(&shutdown, target);
        drop(held_node);

        let error = reconcile.await.unwrap_err();
        assert_eq!(error, expected_error);
        assert!(!legacy_resources_called.load(Ordering::SeqCst));
        assert!(data.is_dir());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"previous-install-wal");
        let parent = data.parent().unwrap();
        let has_set_aside = std::fs::read_dir(parent)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains(crate::previous_install::SET_ASIDE_INFIX)
            });
        assert!(!has_set_aside);
        assert!(state.store.lock().await.previous_install_notice.is_none());

        if matches!(target, TestShutdownTarget::ReadyToExit) {
            let recovery_required = crate::reconcile_previous_managed_node_before_recovery(
                &state,
                &config,
                true,
                None,
                None,
                crate::node_manager::TestnetResources::default,
                || None,
            )
            .await
            .unwrap();
            assert!(!recovery_required);
            assert!(!sentinel.exists());
            let notice = state
                .store
                .lock()
                .await
                .previous_install_notice
                .clone()
                .expect("control run must set aside previous install data");
            let set_aside_path = PathBuf::from(&notice.set_aside_data_dir);
            assert!(set_aside_path.is_dir());
            assert_eq!(
                std::fs::read(set_aside_path.join("state.wal")).unwrap(),
                b"previous-install-wal"
            );
        }
    }

    let (_temp, _app_data, _data, configured, state) = configured_test_state();
    let config = NodeConfig {
        data_dir: configured,
        ..NodeConfig::default()
    };
    let shutdown = AppShutdown::new();
    let error = crate::reconcile_previous_managed_node_before_recovery(
        &state,
        &config,
        false,
        Some("should not be installed during shutdown".into()),
        None,
        || {
            let _ = enter_shutdown_target(&shutdown, TestShutdownTarget::Draining);
            crate::node_manager::TestnetResources::default()
        },
        || shutdown.status_error(),
    )
    .await
    .unwrap_err();
    assert_eq!(error, APP_CLOSING_ERROR);
    commands::prepare_update_relaunch_inner(&state, AppUpdateBoundary::Ordinary)
        .await
        .unwrap();
    commands::abort_update_relaunch_inner(&state).await.unwrap();
}

#[test]
fn updater_and_reconciliation_entrypoints_pass_per_app_shutdown_rechecks() {
    let commands_source = include_str!("commands.rs");
    let lib_source = include_str!("lib.rs");

    assert!(commands_source.contains("prepare_update_relaunch_with_shutdown("));
    assert!(commands_source.contains("try_prepare_auto_update_relaunch_with_shutdown("));
    assert!(commands_source.contains("begin_update_handoff_with_shutdown("));
    assert!(commands_source.contains("abort_update_relaunch_with_shutdown("));
    assert!(lib_source.contains("reconcile_previous_managed_node_before_recovery("));
}
