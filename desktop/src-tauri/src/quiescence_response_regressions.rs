struct QuiescenceRegressionDir(PathBuf);

impl Drop for QuiescenceRegressionDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct QuiescenceRegressionManagerGuard {
    manager: NodeManager,
}

impl QuiescenceRegressionManagerGuard {
    async fn cleanup(mut self) {
        self.manager.kill_test_child().await;
        self.manager.shutdown_control = None;
        self.manager.update_lifecycle_lock = None;
        self.manager.update_restart_plan = None;
        self.manager.auto_quiescence = None;
    }
}

impl Drop for QuiescenceRegressionManagerGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.manager.child.take() {
            let _ = child.start_kill();
        }
        self.manager.clear_desired_running();
        self.manager.shutdown_control = None;
        self.manager.lifecycle_lock = None;
        self.manager.update_lifecycle_lock = None;
        self.manager.active_launch_plan = None;
        self.manager.update_restart_plan = None;
        self.manager.auto_quiescence = None;
    }
}

fn quiescence_regression_distinct_pid(pid: u32) -> u32 {
    pid.checked_add(1).unwrap_or(1)
}

fn quiescence_regression_request(
    pid: u32,
    receipt_nonce: [u8; 32],
    request_id: [u8; 32],
    action: arc_crypto::secret_file::DesktopWorkerQuiescenceAction,
) -> arc_crypto::secret_file::DesktopWorkerQuiescenceRequest {
    arc_crypto::secret_file::DesktopWorkerQuiescenceRequest {
        pid,
        receipt_nonce,
        request_id,
        action,
        timeout_ms: 5_000,
        lease_deadline_unix_ms: worker_control_now_ms().unwrap().saturating_add(15_000),
    }
}

fn quiescence_regression_attached_manager(
    label: &str,
) -> (
    QuiescenceRegressionDir,
    PathBuf,
    QuiescenceRegressionManagerGuard,
) {
    use arc_crypto::secret_file as sf;

    let root = QuiescenceRegressionDir(resource_test_dir(label));
    sf::secure_private_directory_tree(&root.0).unwrap();
    let data = root.0.join("data-v3");
    let configured = data.to_string_lossy().into_owned();
    let lifecycle_lock = acquire_managed_lifecycle_lock(&configured).unwrap();
    let (control, genesis) =
        receipt_control_for_executable(&data, &std::env::current_exe().unwrap());
    let binary = root.0.join("arc-node-quiescence-plan");
    let validator_key = root.0.join("validator.json");
    let seeds = root.0.join("testnet-seeds.txt");
    std::fs::write(&binary, b"fixture executable bytes").unwrap();
    std::fs::write(&validator_key, b"exact validator identity").unwrap();
    std::fs::write(&seeds, b"seed.example:9001\n").unwrap();
    let config = NodeConfig {
        role: "observer".into(),
        model_path: None,
        data_dir: configured.clone(),
        rpc_port: 29_290,
        p2p_port: 29_291,
        worker_threads: None,
        ..NodeConfig::default()
    };
    let resources = TestnetResources {
        seeds_file: Some(seeds),
        genesis_file: Some(genesis),
    };
    let plan = ManagedLaunchPlan::capture(&config, &validator_key, &binary, &resources).unwrap();
    let canonical_data = control.data_dir.clone();
    let mut manager = NodeManager::new();
    manager.configure_managed_data_dir(&configured).unwrap();
    manager.lifecycle_lock = Some(lifecycle_lock);
    manager.shutdown_control = Some(control);
    manager.active_launch_plan = Some(plan);
    manager.desired_running = true;
    manager.attach_live_child_for_test();
    (
        root,
        canonical_data,
        QuiescenceRegressionManagerGuard { manager },
    )
}

#[cfg(unix)]
fn quiescence_regression_unix_live_fixture(
    label: &str,
) -> (
    QuiescenceRegressionDir,
    String,
    QuiescenceRegressionManagerGuard,
) {
    use arc_crypto::secret_file as sf;
    use std::os::unix::fs::PermissionsExt as _;

    let (rpc_port, p2p_port) = reserve_test_port_range();
    let root = QuiescenceRegressionDir(resource_test_dir(label));
    let data = root.0.join("data-v3");
    sf::secure_private_directory_tree(&data).unwrap();
    let configured = data.to_string_lossy().into_owned();
    let binary = root.0.join("arc-node-quiescence-fixture");
    let validator_key = root.0.join("validator.json");
    let seeds = root.0.join("testnet-seeds.txt");
    let genesis = root.0.join("genesis.toml");
    std::fs::write(
        &binary,
        b"#!/bin/sh\nif [ \"${1-}\" = --help ]; then\n  printf '%s\\n' '--validator-key-file --desktop-shutdown-token-file --desktop-lifecycle-nonce --no-community --no-model-autodiscovery'\n  exit 0\nfi\ndata_dir=''\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --data-dir ]; then data_dir=\"$2\"; shift 2; else shift; fi\ndone\ni=0\nwhile [ ! -f \"$data_dir/.arc-desktop-control/request\" ] && [ \"$i\" -lt 6000 ]; do\n  sleep 0.01\n  i=$((i + 1))\ndone\nsleep 0.05\nrm -f \"$data_dir/.arc-desktop-control/request\"\nexit 0\n",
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
    let plan = ManagedLaunchPlan::capture(&config, &validator_key, &binary, &resources).unwrap();
    let mut manager = NodeManager::new();
    manager.configure_managed_data_dir(&configured).unwrap();
    manager.update_lifecycle_lock = Some(acquire_managed_lifecycle_lock(&configured).unwrap());
    manager.update_restart_plan = Some(plan);
    manager.update_restart_was_desired = true;
    (
        root,
        configured,
        QuiescenceRegressionManagerGuard { manager },
    )
}

async fn quiescence_regression_wait_for_request_file(request_path: &Path, timeout: Duration) {
    tokio::time::timeout(timeout, async {
        while !request_path.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("desktop must publish an authenticated worker quiescence request");
}

#[cfg(unix)]
#[tokio::test]
async fn quiescence_regression_two_sequential_prepares_with_persisted_resumed_response() {
    use arc_crypto::secret_file as sf;

    let (root, configured, mut guard) =
        quiescence_regression_unix_live_fixture("quiescence-seq-same-pid");
    guard.manager.abort_update_relaunch().await.unwrap();
    let original_pid = guard.manager.pid().unwrap();
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let data = control.data_dir.clone();
    let token = control.token_bytes().unwrap();
    let nonce = control.receipt_nonce.unwrap();
    let executable = control.receipt_executable.clone().unwrap();
    let genesis = control.receipt_genesis.clone().unwrap();
    let request_path = data
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(sf::DESKTOP_WORKER_QUIESCENCE_REQUEST_FILE_NAME);

    let initial_stale_id = [0x11; 32];
    sf::publish_desktop_worker_quiescence_response(
        &data,
        sf::DesktopWorkerQuiescenceResponse {
            pid: original_pid,
            receipt_nonce: nonce,
            request_id: initial_stale_id,
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        },
    )
    .unwrap();

    let first_data = data.clone();
    let first_request_path = request_path.clone();
    let first_responder = tokio::spawn(async move {
        quiescence_regression_wait_for_request_file(&first_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let quiesce =
            sf::take_desktop_worker_quiescence_request(&first_data, original_pid, &token, &nonce)
                .unwrap()
                .expect("first authenticated quiesce request must be present");
        assert_eq!(quiesce.action, sf::DesktopWorkerQuiescenceAction::Quiesce);
        assert_ne!(quiesce.request_id, initial_stale_id);
        sf::publish_desktop_worker_quiescence_response(
            &first_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid: original_pid,
                receipt_nonce: nonce,
                request_id: quiesce.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
                active_jobs: 1,
            },
        )
        .unwrap();

        quiescence_regression_wait_for_request_file(&first_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let resume =
            sf::take_desktop_worker_quiescence_request(&first_data, original_pid, &token, &nonce)
                .unwrap()
                .expect("authenticated resume request must be present");
        assert_eq!(resume.action, sf::DesktopWorkerQuiescenceAction::Resume);
        assert_eq!(resume.request_id, quiesce.request_id);
        sf::publish_desktop_worker_quiescence_response(
            &first_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid: original_pid,
                receipt_nonce: nonce,
                request_id: resume.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Resumed,
                active_jobs: 0,
            },
        )
        .unwrap();
        quiesce.request_id
    });

    let first_result = guard.manager.prepare_auto_update_relaunch().await.unwrap();
    let first_request_id = first_responder.await.unwrap();
    assert!(matches!(
        first_result,
        crate::auto_update::PrepareResult::Busy { active_jobs: 0, .. }
    ));
    assert_eq!(guard.manager.pid(), Some(original_pid));
    assert!(guard
        .manager
        .child
        .as_mut()
        .unwrap()
        .try_wait()
        .unwrap()
        .is_none());
    assert!(guard.manager.auto_quiescence.is_none());
    assert!(guard.manager.update_lifecycle_lock.is_none());
    assert_eq!(
        sf::read_desktop_worker_quiescence_response(&data, original_pid, &nonce, &first_request_id)
            .unwrap(),
        Some(sf::DesktopWorkerQuiescenceResponse {
            pid: original_pid,
            receipt_nonce: nonce,
            request_id: first_request_id,
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        })
    );

    let second_data = data.clone();
    let second_request_path = request_path.clone();
    let second_responder = tokio::spawn(async move {
        quiescence_regression_wait_for_request_file(&second_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let quiesce =
            sf::take_desktop_worker_quiescence_request(&second_data, original_pid, &token, &nonce)
                .unwrap()
                .expect("second authenticated quiesce request must be present");
        assert_eq!(quiesce.action, sf::DesktopWorkerQuiescenceAction::Quiesce);
        assert_ne!(quiesce.request_id, first_request_id);
        sf::acknowledge_desktop_shutdown_receipt(
            &second_data,
            &token,
            &nonce,
            &executable,
            &genesis,
        )
        .unwrap();
        sf::publish_desktop_worker_quiescence_response(
            &second_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid: original_pid,
                receipt_nonce: nonce,
                request_id: quiesce.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
                active_jobs: 0,
            },
        )
        .unwrap();
        quiesce.request_id
    });

    let second_result = guard.manager.prepare_auto_update_relaunch().await.unwrap();
    let second_request_id = second_responder.await.unwrap();
    assert_ne!(second_request_id, first_request_id);
    assert_eq!(second_result, crate::auto_update::PrepareResult::Prepared);
    assert!(guard.manager.child.is_none());
    assert!(guard.manager.auto_quiescence.is_none());
    assert!(guard.manager.update_lifecycle_lock.is_some());
    assert!(guard.manager.update_restart_plan.is_some());
    assert!(acquire_managed_lifecycle_lock(&configured).is_err());

    guard.manager.abort_update_relaunch().await.unwrap();
    assert!(guard
        .manager
        .pid()
        .is_some_and(|restarted| restarted != original_pid));
    assert!(guard.manager.desired_running);
    assert!(guard.manager.update_lifecycle_lock.is_none());
    assert!(guard.manager.auto_quiescence.is_none());

    guard.cleanup().await;
    drop(root);
}

#[tokio::test]
async fn quiescence_regression_sequential_prepare_and_resume_with_stale_response() {
    use arc_crypto::secret_file as sf;

    let (root, data, mut guard) =
        quiescence_regression_attached_manager("quiescence-seq-cross-platform");
    let pid = guard.manager.pid().unwrap();
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let token = control.token_bytes().unwrap();
    let nonce = control.receipt_nonce.unwrap();
    let request_path = data
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(sf::DESKTOP_WORKER_QUIESCENCE_REQUEST_FILE_NAME);

    let initial_stale_id = [0x21; 32];
    sf::publish_desktop_worker_quiescence_response(
        &data,
        sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: initial_stale_id,
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        },
    )
    .unwrap();

    let first_data = data.clone();
    let first_request_path = request_path.clone();
    let first_responder = tokio::spawn(async move {
        quiescence_regression_wait_for_request_file(&first_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let quiesce = sf::take_desktop_worker_quiescence_request(&first_data, pid, &token, &nonce)
            .unwrap()
            .expect("first authenticated quiesce request must be present");
        assert_eq!(quiesce.action, sf::DesktopWorkerQuiescenceAction::Quiesce);
        assert_ne!(quiesce.request_id, initial_stale_id);
        sf::publish_desktop_worker_quiescence_response(
            &first_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid,
                receipt_nonce: nonce,
                request_id: quiesce.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Error,
                active_jobs: 0,
            },
        )
        .unwrap();

        quiescence_regression_wait_for_request_file(&first_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let resume = sf::take_desktop_worker_quiescence_request(&first_data, pid, &token, &nonce)
            .unwrap()
            .expect("authenticated resume request must be present");
        assert_eq!(resume.action, sf::DesktopWorkerQuiescenceAction::Resume);
        assert_eq!(resume.request_id, quiesce.request_id);
        sf::publish_desktop_worker_quiescence_response(
            &first_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid,
                receipt_nonce: nonce,
                request_id: resume.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Resumed,
                active_jobs: 0,
            },
        )
        .unwrap();
        quiesce.request_id
    });

    let first_result = guard.manager.prepare_auto_update_relaunch().await.unwrap();
    let first_request_id = first_responder.await.unwrap();
    assert!(matches!(
        first_result,
        crate::auto_update::PrepareResult::Busy { active_jobs: 0, .. }
    ));
    assert_eq!(guard.manager.pid(), Some(pid));
    assert!(guard.manager.auto_quiescence.is_none());
    assert!(guard.manager.update_lifecycle_lock.is_none());
    assert_eq!(
        sf::read_desktop_worker_quiescence_response(&data, pid, &nonce, &first_request_id).unwrap(),
        Some(sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: first_request_id,
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        })
    );

    let second_data = data.clone();
    let second_request_path = request_path.clone();
    let second_responder = tokio::spawn(async move {
        quiescence_regression_wait_for_request_file(&second_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let quiesce = sf::take_desktop_worker_quiescence_request(&second_data, pid, &token, &nonce)
            .unwrap()
            .expect("second authenticated quiesce request must be present");
        assert_eq!(quiesce.action, sf::DesktopWorkerQuiescenceAction::Quiesce);
        assert_ne!(quiesce.request_id, first_request_id);
        sf::publish_desktop_worker_quiescence_response(
            &second_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid,
                receipt_nonce: nonce,
                request_id: quiesce.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Busy,
                active_jobs: 2,
            },
        )
        .unwrap();
        quiesce.request_id
    });

    let second_result = guard.manager.prepare_auto_update_relaunch().await.unwrap();
    let second_request_id = second_responder.await.unwrap();
    assert_ne!(second_request_id, first_request_id);
    assert!(matches!(
        second_result,
        crate::auto_update::PrepareResult::Busy { active_jobs: 2, .. }
    ));
    assert_eq!(guard.manager.pid(), Some(pid));
    assert!(guard
        .manager
        .child
        .as_mut()
        .unwrap()
        .try_wait()
        .unwrap()
        .is_none());
    assert!(guard.manager.auto_quiescence.is_none());
    assert!(guard.manager.update_lifecycle_lock.is_none());

    guard.cleanup().await;
    drop(root);
}

#[tokio::test]
async fn quiescence_regression_prior_lifecycle_pid_and_nonce_wait_for_exact_reply() {
    use arc_crypto::secret_file as sf;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (root, data, mut guard) =
        quiescence_regression_attached_manager("quiescence-prior-lifecycle");
    let current_pid = guard.manager.pid().unwrap();
    let old_pid = quiescence_regression_distinct_pid(current_pid);
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let token = control.token_bytes().unwrap();
    let current_nonce = control.receipt_nonce.unwrap();
    let mut old_nonce = current_nonce;
    old_nonce[0] ^= 0xff;
    let request_path = data
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(sf::DESKTOP_WORKER_QUIESCENCE_REQUEST_FILE_NAME);

    sf::publish_desktop_worker_quiescence_response(
        &data,
        sf::DesktopWorkerQuiescenceResponse {
            pid: old_pid,
            receipt_nonce: old_nonce,
            request_id: [0x31; 32],
            status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        },
    )
    .unwrap();

    let prepare_data = data.clone();
    let prepare_request_path = request_path.clone();
    let responder = tokio::spawn(async move {
        quiescence_regression_wait_for_request_file(&prepare_request_path, Duration::from_secs(5))
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let quiesce = sf::take_desktop_worker_quiescence_request(
            &prepare_data,
            current_pid,
            &token,
            &current_nonce,
        )
        .unwrap()
        .expect("authenticated quiesce request must be present");
        assert_eq!(quiesce.action, sf::DesktopWorkerQuiescenceAction::Quiesce);
        sf::publish_desktop_worker_quiescence_response(
            &prepare_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid: current_pid,
                receipt_nonce: current_nonce,
                request_id: quiesce.request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Busy,
                active_jobs: 1,
            },
        )
        .unwrap();
    });

    let prepare_result = guard.manager.prepare_auto_update_relaunch().await.unwrap();
    responder.await.unwrap();
    assert!(matches!(
        prepare_result,
        crate::auto_update::PrepareResult::Busy { active_jobs: 1, .. }
    ));
    assert_eq!(guard.manager.pid(), Some(current_pid));
    assert!(guard.manager.auto_quiescence.is_none());

    let wait_request_id = [0x32; 32];
    let wait_request = quiescence_regression_request(
        current_pid,
        current_nonce,
        wait_request_id,
        sf::DesktopWorkerQuiescenceAction::Quiesce,
    );
    for (stale_pid, stale_nonce) in [
        (old_pid, current_nonce),
        (current_pid, old_nonce),
        (old_pid, old_nonce),
    ] {
        sf::publish_desktop_worker_quiescence_response(
            &data,
            sf::DesktopWorkerQuiescenceResponse {
                pid: stale_pid,
                receipt_nonce: stale_nonce,
                request_id: wait_request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
                active_jobs: 0,
            },
        )
        .unwrap();
        assert_eq!(
            guard
                .manager
                .wait_worker_control(wait_request, Duration::from_millis(120), false)
                .await
                .unwrap(),
            None
        );
    }

    let exact_published = Arc::new(AtomicBool::new(false));
    let exact_published_writer = Arc::clone(&exact_published);
    let exact = sf::DesktopWorkerQuiescenceResponse {
        pid: current_pid,
        receipt_nonce: current_nonce,
        request_id: wait_request_id,
        status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
        active_jobs: 0,
    };
    let writer_data = data.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        exact_published_writer.store(true, Ordering::SeqCst);
        sf::publish_desktop_worker_quiescence_response(&writer_data, exact).unwrap();
    });

    let observed = guard
        .manager
        .wait_worker_control(wait_request, Duration::from_secs(3), false)
        .await
        .unwrap();
    writer.await.unwrap();
    assert!(exact_published.load(Ordering::SeqCst));
    assert_eq!(observed, Some(exact));

    guard.cleanup().await;
    drop(root);
}

#[tokio::test]
async fn quiescence_regression_resume_ignores_same_request_quiesced_until_resumed() {
    use arc_crypto::secret_file as sf;
    use std::sync::atomic::{AtomicBool, Ordering};

    let (root, data, mut guard) =
        quiescence_regression_attached_manager("quiescence-resume-ignores-quiesced");
    let pid = guard.manager.pid().unwrap();
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let token = control.token_bytes().unwrap();
    let nonce = control.receipt_nonce.unwrap();
    let request_id = [0x44; 32];
    let request = quiescence_regression_request(
        pid,
        nonce,
        request_id,
        sf::DesktopWorkerQuiescenceAction::Quiesce,
    );
    let request_path = data
        .join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME)
        .join(sf::DESKTOP_WORKER_QUIESCENCE_REQUEST_FILE_NAME);

    sf::publish_desktop_worker_quiescence_response(
        &data,
        sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id,
            status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        },
    )
    .unwrap();

    assert_eq!(
        guard
            .manager
            .wait_worker_control(request, Duration::from_millis(140), true)
            .await
            .unwrap(),
        None
    );

    guard.manager.auto_quiescence = Some(request);
    let resumed_published = Arc::new(AtomicBool::new(false));
    let resumed_published_writer = Arc::clone(&resumed_published);
    let responder_data = data.clone();
    let responder = tokio::spawn(async move {
        quiescence_regression_wait_for_request_file(&request_path, Duration::from_secs(5)).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let taken =
            sf::take_desktop_worker_quiescence_request(&responder_data, pid, &token, &nonce)
                .unwrap()
                .expect("authenticated resume request must be present");
        assert_eq!(taken.action, sf::DesktopWorkerQuiescenceAction::Resume);
        assert_eq!(taken.request_id, request_id);
        resumed_published_writer.store(true, Ordering::SeqCst);
        sf::publish_desktop_worker_quiescence_response(
            &responder_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid,
                receipt_nonce: nonce,
                request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Resumed,
                active_jobs: 0,
            },
        )
        .unwrap();
    });

    guard.manager.resume_auto_update_worker().await.unwrap();
    responder.await.unwrap();
    assert!(resumed_published.load(Ordering::SeqCst));
    assert!(guard.manager.auto_quiescence.is_none());
    assert_eq!(guard.manager.pid(), Some(pid));

    guard.cleanup().await;
    drop(root);
}

#[tokio::test]
async fn quiescence_regression_malformed_and_unsafe_replies_fail_immediately() {
    use arc_crypto::secret_file as sf;

    let (root, data, mut guard) =
        quiescence_regression_attached_manager("quiescence-malformed-unsafe");
    let pid = guard.manager.pid().unwrap();
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let token = control.token_bytes().unwrap();
    let nonce = control.receipt_nonce.unwrap();
    let control_dir = data.join(DESKTOP_SHUTDOWN_CONTROL_DIR_NAME);
    let response_path = control_dir.join(sf::DESKTOP_WORKER_QUIESCENCE_RESPONSE_FILE_NAME);
    let request_id = [0x55; 32];
    let request = quiescence_regression_request(
        pid,
        nonce,
        request_id,
        sf::DesktopWorkerQuiescenceAction::Quiesce,
    );

    let stale = sf::DesktopWorkerQuiescenceResponse {
        pid: quiescence_regression_distinct_pid(pid),
        receipt_nonce: [0x56; 32],
        request_id: [0x57; 32],
        status: sf::DesktopWorkerQuiescenceStatus::Resumed,
        active_jobs: 0,
    };
    sf::publish_desktop_worker_quiescence_response(&data, stale).unwrap();
    let stale_bytes = std::fs::read(&response_path).unwrap();

    let mut trailing = stale_bytes.clone();
    trailing.extend_from_slice(b"extra=1\n");
    let mut oversized = stale_bytes.clone();
    oversized.resize(2048, b'a');

    for (payload, resumed_only) in [
        (trailing.as_slice(), false),
        (trailing.as_slice(), true),
        (b"corrupt\n".as_slice(), false),
        (oversized.as_slice(), false),
    ] {
        sf::durably_replace_private(&response_path, payload).unwrap();
        let started = Instant::now();
        let error = guard
            .manager
            .wait_worker_control(request, Duration::from_secs(5), resumed_only)
            .await
            .expect_err("malformed or oversized reply must fail immediately");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "malformed reply spun instead of failing closed immediately: {error:#}"
        );
    }

    std::fs::remove_file(&response_path).unwrap();
    std::fs::create_dir(&response_path).unwrap();
    let dir_started = Instant::now();
    assert!(guard
        .manager
        .wait_worker_control(request, Duration::from_secs(5), false)
        .await
        .is_err());
    assert!(dir_started.elapsed() < Duration::from_secs(2));
    std::fs::remove_dir(&response_path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt as _};

        sf::publish_desktop_worker_quiescence_response(&data, stale).unwrap();
        std::fs::set_permissions(&response_path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let mode_started = Instant::now();
        assert!(guard
            .manager
            .wait_worker_control(request, Duration::from_secs(5), false)
            .await
            .is_err());
        assert!(mode_started.elapsed() < Duration::from_secs(2));
        std::fs::set_permissions(&response_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        sf::publish_desktop_worker_quiescence_response(
            &data,
            sf::DesktopWorkerQuiescenceResponse {
                pid,
                receipt_nonce: nonce,
                request_id,
                status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
                active_jobs: 0,
            },
        )
        .unwrap();
        let exact_bytes = std::fs::read(&response_path).unwrap();
        std::fs::remove_file(&response_path).unwrap();
        let external_target = root.0.join("external-quiescence-response");
        sf::durably_replace_private(&external_target, &exact_bytes).unwrap();
        symlink(&external_target, &response_path).unwrap();

        let link_started = Instant::now();
        assert!(guard
            .manager
            .wait_worker_control(request, Duration::from_secs(5), false)
            .await
            .is_err());
        assert!(link_started.elapsed() < Duration::from_secs(2));
        assert!(std::fs::symlink_metadata(&response_path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&external_target).unwrap(), exact_bytes);
        std::fs::remove_file(&response_path).unwrap();
    }

    #[cfg(windows)]
    {
        std::fs::write(&response_path, &stale_bytes).unwrap();
        let dacl_started = Instant::now();
        assert!(guard
            .manager
            .wait_worker_control(request, Duration::from_secs(5), false)
            .await
            .is_err());
        assert!(dacl_started.elapsed() < Duration::from_secs(2));
        std::fs::remove_file(&response_path).unwrap();
    }

    sf::durably_replace_private(&response_path, &trailing).unwrap();
    let prepare_started = Instant::now();
    assert!(guard.manager.prepare_auto_update_relaunch().await.is_err());
    assert!(prepare_started.elapsed() < Duration::from_secs(2));
    assert!(guard.manager.auto_quiescence.is_some());
    assert_eq!(guard.manager.pid(), Some(pid));
    let pending = sf::take_desktop_worker_quiescence_request(&data, pid, &token, &nonce)
        .unwrap()
        .expect("failed prepare should leave its authenticated request intact");
    assert_eq!(
        Some(pending.request_id),
        guard.manager.auto_quiescence.map(|req| req.request_id)
    );

    guard.cleanup().await;
    drop(root);
}

#[tokio::test]
async fn quiescence_regression_valid_stale_or_absent_reply_times_out_bounded() {
    use arc_crypto::secret_file as sf;

    let (root, data, guard) = quiescence_regression_attached_manager("quiescence-bounded-timeout");
    let pid = guard.manager.pid().unwrap();
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let token = control.token_bytes().unwrap();
    let nonce = control.receipt_nonce.unwrap();
    let executable = control.receipt_executable.clone().unwrap();
    let genesis = control.receipt_genesis.clone().unwrap();
    let request_id = [0x66; 32];
    let request = quiescence_regression_request(
        pid,
        nonce,
        request_id,
        sf::DesktopWorkerQuiescenceAction::Quiesce,
    );
    let timeout = Duration::from_millis(160);

    let absent_started = Instant::now();
    assert_eq!(
        guard
            .manager
            .wait_worker_control(request, timeout, false)
            .await
            .unwrap(),
        None
    );
    assert!(absent_started.elapsed() >= timeout);
    assert!(absent_started.elapsed() < Duration::from_secs(3));

    sf::publish_desktop_worker_quiescence_response(
        &data,
        sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: [0x67; 32],
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        },
    )
    .unwrap();
    for resumed_only in [false, true] {
        let stale_started = Instant::now();
        assert_eq!(
            guard
                .manager
                .wait_worker_control(request, timeout, resumed_only)
                .await
                .unwrap(),
            None
        );
        assert!(stale_started.elapsed() >= timeout);
        assert!(stale_started.elapsed() < Duration::from_secs(3));
    }

    let mut old_nonce = nonce;
    old_nonce[0] ^= 0xff;
    sf::publish_desktop_worker_quiescence_response(
        &data,
        sf::DesktopWorkerQuiescenceResponse {
            pid: quiescence_regression_distinct_pid(pid),
            receipt_nonce: old_nonce,
            request_id,
            status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: 0,
        },
    )
    .unwrap();
    let prior_started = Instant::now();
    assert_eq!(
        guard
            .manager
            .wait_worker_control(request, timeout, false)
            .await
            .unwrap(),
        None
    );
    assert!(prior_started.elapsed() >= timeout);
    assert!(prior_started.elapsed() < Duration::from_secs(3));
    assert!(
        sf::validate_desktop_shutdown_receipt(&data, &token, &nonce, &executable, &genesis)
            .unwrap()
    );

    guard.cleanup().await;
    drop(root);
}

#[tokio::test]
async fn quiescence_regression_concurrent_response_replacement_and_poll() {
    use arc_crypto::secret_file as sf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Barrier;

    let (root, data, guard) =
        quiescence_regression_attached_manager("quiescence-concurrent-replace");
    let pid = guard.manager.pid().unwrap();
    let control = guard.manager.shutdown_control.as_ref().unwrap();
    let nonce = control.receipt_nonce.unwrap();

    for round in 0..24u8 {
        let request_id = [round.wrapping_add(1); 32];
        let initial_stale = sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: [round.wrapping_add(101); 32],
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        };
        let mid_stale = sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id: [round.wrapping_add(151); 32],
            status: sf::DesktopWorkerQuiescenceStatus::Resumed,
            active_jobs: 0,
        };
        let exact = sf::DesktopWorkerQuiescenceResponse {
            pid,
            receipt_nonce: nonce,
            request_id,
            status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
            active_jobs: u64::from(round),
        };
        sf::publish_desktop_worker_quiescence_response(&data, initial_stale).unwrap();

        let barrier = Barrier::new(2);
        let writer_failed = AtomicBool::new(false);
        let (writer_result, reader_result) = std::thread::scope(|scope| {
            let writer_data = data.as_path();
            let reader_data = data.as_path();
            let barrier_ref = &barrier;
            let failed_ref = &writer_failed;

            let writer = scope.spawn(move || -> std::io::Result<()> {
                barrier_ref.wait();
                if let Err(error) =
                    sf::publish_desktop_worker_quiescence_response(writer_data, mid_stale)
                {
                    failed_ref.store(true, Ordering::Release);
                    return Err(error);
                }
                if let Err(error) =
                    sf::publish_desktop_worker_quiescence_response(writer_data, exact)
                {
                    failed_ref.store(true, Ordering::Release);
                    return Err(error);
                }
                Ok(())
            });

            let reader = scope.spawn(move || {
                barrier_ref.wait();
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    match sf::read_desktop_worker_quiescence_response(
                        reader_data,
                        pid,
                        &nonce,
                        &request_id,
                    ) {
                        Ok(Some(response)) => return Ok(response),
                        Ok(None) => {
                            if failed_ref.load(Ordering::Acquire) {
                                return Err(std::io::Error::other(
                                    "writer failed before publishing exact quiescence response",
                                ));
                            }
                            if Instant::now() >= deadline {
                                return Err(std::io::Error::new(
                                    std::io::ErrorKind::TimedOut,
                                    "timed out polling concurrently replaced quiescence response",
                                ));
                            }
                            std::thread::yield_now();
                        }
                        Err(error) => return Err(error),
                    }
                }
            });

            (writer.join().unwrap(), reader.join().unwrap())
        });

        writer_result.unwrap_or_else(|error| {
            panic!("round {round}: concurrent response publish failed: {error}")
        });
        let observed = reader_result.unwrap_or_else(|error| {
            panic!("round {round}: concurrent response poll failed: {error}")
        });
        assert_eq!(observed, exact, "round {round}: observed unexpected reply");
    }

    let final_request_id = [0xee; 32];
    let final_request = quiescence_regression_request(
        pid,
        nonce,
        final_request_id,
        sf::DesktopWorkerQuiescenceAction::Quiesce,
    );
    let final_exact = sf::DesktopWorkerQuiescenceResponse {
        pid,
        receipt_nonce: nonce,
        request_id: final_request_id,
        status: sf::DesktopWorkerQuiescenceStatus::Quiesced,
        active_jobs: 0,
    };
    let publisher_data = data.clone();
    let publisher = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::thread::sleep(Duration::from_millis(40));
        sf::publish_desktop_worker_quiescence_response(
            &publisher_data,
            sf::DesktopWorkerQuiescenceResponse {
                pid,
                receipt_nonce: nonce,
                request_id: [0xed; 32],
                status: sf::DesktopWorkerQuiescenceStatus::Resumed,
                active_jobs: 0,
            },
        )?;
        std::thread::sleep(Duration::from_millis(40));
        sf::publish_desktop_worker_quiescence_response(&publisher_data, final_exact)
    });

    let observed = guard
        .manager
        .wait_worker_control(final_request, Duration::from_secs(5), false)
        .await
        .unwrap();
    publisher.await.unwrap().unwrap();
    assert_eq!(observed, Some(final_exact));

    guard.cleanup().await;
    drop(root);
}
