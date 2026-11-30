use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use tauri::{AppHandle, Emitter as _, Manager as _};
use tauri_plugin_dialog::{DialogExt as _, MessageDialogKind};

pub(crate) const TAURI_RESTART_EXIT_CODE: i32 = i32::MAX;
pub(crate) const APP_CLOSING_ERROR: &str = "ARC is closing";
pub(crate) const SHUTDOWN_ERROR_EVENT: &str = "desktop-shutdown-error";
const SHUTDOWN_ERROR_DIALOG_TITLE: &str = "ARC could not quit cleanly";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownPhase {
    Running,
    Draining { exit_code: i32, attempt: u64 },
    Failed { attempt: u64, error: String },
    ReadyToExit { exit_code: i32 },
    UpdaterRestart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DrainTicket {
    pub(crate) exit_code: i32,
    pub(crate) attempt: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeginShutdown {
    StartDrain(DrainTicket),
    AlreadyDraining { attempt: u64 },
    AlreadyReadyToExit { exit_code: i32 },
    UpdaterRestartInProgress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitRequestDecision {
    AllowStartupFailureExit,
    AllowUpdaterRestart,
    AllowReadyExit,
    StartDrain(DrainTicket),
    PreventWhileDraining { attempt: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitRequestedAction {
    PreventExit,
    AllowExit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowCloseAction {
    HideToTray,
    RequestAppShutdown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ManagedNodeStopOutcome {
    StoppedCleanly,
    SkippedOtherDesktopOwner,
    PreservedUpdaterFence,
    AlreadyIdleWithUnprovenReceipt { detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShutdownStopError {
    pub(crate) detail: String,
    pub(crate) child_still_running: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DrainResult {
    ReadyToExit {
        exit_code: i32,
        outcome: ManagedNodeStopOutcome,
    },
    Failed {
        error: String,
        child_still_running: bool,
    },
    Superseded,
}

struct ShutdownStateInner {
    phase: ShutdownPhase,
    next_attempt: u64,
}

#[derive(Clone)]
pub(crate) struct AppShutdown {
    inner: Arc<Mutex<ShutdownStateInner>>,
}

impl Default for AppShutdown {
    fn default() -> Self {
        Self::new()
    }
}

impl AppShutdown {
    pub(crate) fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ShutdownStateInner {
                phase: ShutdownPhase::Running,
                next_attempt: 0,
            })),
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, ShutdownStateInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> ShutdownPhase {
        self.lock_inner().phase.clone()
    }

    pub(crate) fn is_shutdown_active(&self) -> bool {
        !matches!(self.lock_inner().phase, ShutdownPhase::Running)
    }

    pub(crate) fn status_error(&self) -> Option<String> {
        match &self.lock_inner().phase {
            ShutdownPhase::Running => None,
            ShutdownPhase::Draining { .. }
            | ShutdownPhase::ReadyToExit { .. }
            | ShutdownPhase::UpdaterRestart => Some(APP_CLOSING_ERROR.to_owned()),
            ShutdownPhase::Failed { error, .. } => Some(error.clone()),
        }
    }

    fn start_drain_locked(inner: &mut ShutdownStateInner, exit_code: i32) -> DrainTicket {
        let previous_attempt = match inner.phase {
            ShutdownPhase::Failed { attempt, .. } => Some(attempt),
            _ => None,
        };
        inner.next_attempt = inner.next_attempt.saturating_add(1);
        let ticket = DrainTicket {
            exit_code,
            attempt: inner.next_attempt,
        };
        inner.phase = ShutdownPhase::Draining {
            exit_code,
            attempt: ticket.attempt,
        };
        if let Some(previous_attempt) = previous_attempt {
            tracing::info!(
                previous_attempt,
                attempt = ticket.attempt,
                "retrying app shutdown after a failed managed-node drain"
            );
        }
        ticket
    }

    pub(crate) fn begin_shutdown(&self, exit_code: i32) -> BeginShutdown {
        let mut inner = self.lock_inner();
        if exit_code == TAURI_RESTART_EXIT_CODE {
            inner.phase = ShutdownPhase::UpdaterRestart;
            return BeginShutdown::UpdaterRestartInProgress;
        }
        match inner.phase {
            ShutdownPhase::Running | ShutdownPhase::Failed { .. } => {
                BeginShutdown::StartDrain(Self::start_drain_locked(&mut inner, exit_code))
            }
            ShutdownPhase::Draining { attempt, .. } => BeginShutdown::AlreadyDraining { attempt },
            ShutdownPhase::ReadyToExit { exit_code } => {
                BeginShutdown::AlreadyReadyToExit { exit_code }
            }
            ShutdownPhase::UpdaterRestart => BeginShutdown::UpdaterRestartInProgress,
        }
    }

    pub(crate) fn on_exit_requested(
        &self,
        code: Option<i32>,
        startup_failed: bool,
    ) -> ExitRequestDecision {
        if code == Some(TAURI_RESTART_EXIT_CODE) {
            let mut inner = self.lock_inner();
            let interrupted_drain = matches!(inner.phase, ShutdownPhase::Draining { .. });
            inner.phase = ShutdownPhase::UpdaterRestart;
            if interrupted_drain {
                tracing::warn!(
                    "tauri restart exit requested while shutdown drain was active; Tauri ignores prevent_exit for restart requests"
                );
            }
            return ExitRequestDecision::AllowUpdaterRestart;
        }
        if startup_failed {
            return ExitRequestDecision::AllowStartupFailureExit;
        }
        let mut inner = self.lock_inner();
        match inner.phase {
            ShutdownPhase::ReadyToExit { .. } => ExitRequestDecision::AllowReadyExit,
            ShutdownPhase::UpdaterRestart => ExitRequestDecision::AllowUpdaterRestart,
            ShutdownPhase::Draining { attempt, .. } => {
                ExitRequestDecision::PreventWhileDraining { attempt }
            }
            ShutdownPhase::Running | ShutdownPhase::Failed { .. } => {
                let exit_code = code.unwrap_or(0);
                ExitRequestDecision::StartDrain(Self::start_drain_locked(&mut inner, exit_code))
            }
        }
    }

    pub(crate) fn complete_drain_success(&self, ticket: DrainTicket) -> bool {
        let mut inner = self.lock_inner();
        if matches!(
            inner.phase,
            ShutdownPhase::Draining { exit_code, attempt }
                if exit_code == ticket.exit_code && attempt == ticket.attempt
        ) {
            inner.phase = ShutdownPhase::ReadyToExit {
                exit_code: ticket.exit_code,
            };
            true
        } else {
            false
        }
    }

    pub(crate) fn complete_drain_failure(&self, ticket: DrainTicket, error: String) -> bool {
        let mut inner = self.lock_inner();
        if matches!(
            inner.phase,
            ShutdownPhase::Draining { exit_code, attempt }
                if exit_code == ticket.exit_code && attempt == ticket.attempt
        ) {
            inner.phase = ShutdownPhase::Failed {
                attempt: ticket.attempt,
                error,
            };
            true
        } else {
            false
        }
    }
}

pub(crate) fn decide_main_window_close(has_tray: bool) -> WindowCloseAction {
    if has_tray {
        WindowCloseAction::HideToTray
    } else {
        WindowCloseAction::RequestAppShutdown
    }
}

pub(crate) fn format_shutdown_failure_message(
    raw_error: &str,
    child_still_running: bool,
) -> String {
    let detail = crate::paths::redact_home_text(raw_error.trim());
    let detail = if detail.is_empty() {
        "unknown shutdown error".to_owned()
    } else {
        detail
    };
    if child_still_running {
        format!(
            "ARC stayed open because arc-node did not finish its durable shutdown and is still running: {detail}. Retry Quit ARC Node to finish stopping it cleanly."
        )
    } else {
        format!(
            "ARC stayed open because arc-node did not confirm a clean shutdown receipt: {detail}. Its recovery fence remains armed; retry Quit ARC Node to exit and let the next launch run recovery."
        )
    }
}

pub(crate) fn format_shutdown_panic_message(child_still_running: bool) -> String {
    if child_still_running {
        "ARC stayed open because the managed-node shutdown task ended unexpectedly while arc-node is still running. Ownership and durability fences were kept; retry Quit ARC Node to stop it cleanly."
            .to_owned()
    } else {
        "ARC stayed open because the managed-node shutdown task ended unexpectedly before confirming shutdown. Durability fences were kept; retry Quit ARC Node."
            .to_owned()
    }
}

pub(crate) async fn run_supervised_drain<
    StopFut,
    ChildAliveFut,
    CheckAlive,
    OnDisableAwake,
    OnExit,
    OnFailure,
>(
    shutdown: AppShutdown,
    ticket: DrainTicket,
    stop_managed_node: StopFut,
    check_child_alive: CheckAlive,
    disable_sharing_awake: OnDisableAwake,
    exit_app: OnExit,
    report_failure: OnFailure,
) -> DrainResult
where
    StopFut: Future<Output = Result<ManagedNodeStopOutcome, ShutdownStopError>> + Send + 'static,
    ChildAliveFut: Future<Output = bool> + Send,
    CheckAlive: FnOnce() -> ChildAliveFut,
    OnDisableAwake: FnOnce(),
    OnExit: FnOnce(i32),
    OnFailure: FnOnce(&str),
{
    let result = tokio::spawn(stop_managed_node).await;
    disable_sharing_awake();
    match result {
        Ok(Ok(outcome)) => {
            match &outcome {
                ManagedNodeStopOutcome::StoppedCleanly => {
                    tracing::info!(
                        attempt = ticket.attempt,
                        exit_code = ticket.exit_code,
                        "managed node drained cleanly for app shutdown"
                    );
                }
                ManagedNodeStopOutcome::SkippedOtherDesktopOwner => {
                    tracing::info!(
                        attempt = ticket.attempt,
                        exit_code = ticket.exit_code,
                        "app shutdown skipped managed-node stop because another ARC desktop owns it"
                    );
                }
                ManagedNodeStopOutcome::PreservedUpdaterFence => {
                    tracing::info!(
                        attempt = ticket.attempt,
                        exit_code = ticket.exit_code,
                        "app shutdown preserved the active updater lifecycle fence"
                    );
                }
                ManagedNodeStopOutcome::AlreadyIdleWithUnprovenReceipt { detail } => {
                    tracing::warn!(
                        attempt = ticket.attempt,
                        exit_code = ticket.exit_code,
                        %detail,
                        "app shutdown found no running managed node while an unproven shutdown receipt remains armed; leaving the recovery fence intact without claiming clean acknowledgement"
                    );
                }
            }
            if shutdown.complete_drain_success(ticket) {
                exit_app(ticket.exit_code);
                DrainResult::ReadyToExit {
                    exit_code: ticket.exit_code,
                    outcome,
                }
            } else {
                DrainResult::Superseded
            }
        }
        Ok(Err(stop_error)) => {
            let message =
                format_shutdown_failure_message(&stop_error.detail, stop_error.child_still_running);
            tracing::error!(
                attempt = ticket.attempt,
                child_still_running = stop_error.child_still_running,
                error = %message,
                "app shutdown failed to drain managed node; keeping app open and preserving ownership"
            );
            if shutdown.complete_drain_failure(ticket, message.clone()) {
                report_failure(&message);
                DrainResult::Failed {
                    error: message,
                    child_still_running: stop_error.child_still_running,
                }
            } else {
                DrainResult::Superseded
            }
        }
        Err(join_error) => {
            let child_still_running = check_child_alive().await;
            let message = format_shutdown_panic_message(child_still_running);
            tracing::error!(
                attempt = ticket.attempt,
                is_panic = join_error.is_panic(),
                is_cancelled = join_error.is_cancelled(),
                child_still_running,
                "app shutdown drain task ended abnormally; keeping app open and preserving ownership"
            );
            if shutdown.complete_drain_failure(ticket, message.clone()) {
                report_failure(&message);
                DrainResult::Failed {
                    error: message,
                    child_still_running,
                }
            } else {
                DrainResult::Superseded
            }
        }
    }
}

fn app_shutdown_state(app: &AppHandle) -> Option<AppShutdown> {
    app.try_state::<AppShutdown>()
        .map(|s| AppShutdown::clone(&s))
}

pub(crate) fn is_shutdown_active(app: &AppHandle) -> bool {
    app_shutdown_state(app).is_some_and(|shutdown| shutdown.is_shutdown_active())
}

pub(crate) fn status_error_for_app(app: &AppHandle) -> Option<String> {
    app_shutdown_state(app).and_then(|shutdown| shutdown.status_error())
}

pub(crate) fn launch_block_for_app(app: &AppHandle) -> Option<String> {
    status_error_for_app(app)
}

pub(crate) fn ensure_not_shutting_down(app: &AppHandle) -> Result<(), String> {
    if let Some(reason) = launch_block_for_app(app) {
        return Err(reason);
    }
    Ok(())
}

pub(crate) fn request_shutdown(app: &AppHandle, exit_code: i32) {
    if crate::desktop_instance::has_startup_failure(app) {
        crate::sharing_awake::set_enabled(false);
        app.exit(1);
        return;
    }
    let Some(shutdown) = app_shutdown_state(app) else {
        tracing::error!("app shutdown state is not managed; exiting without drain");
        crate::sharing_awake::set_enabled(false);
        app.exit(exit_code);
        return;
    };
    match shutdown.begin_shutdown(exit_code) {
        BeginShutdown::StartDrain(ticket) => start_app_drain(app, shutdown, ticket),
        BeginShutdown::AlreadyDraining { attempt } => {
            tracing::debug!(
                attempt,
                "collapsed duplicate app shutdown request while draining"
            );
        }
        BeginShutdown::AlreadyReadyToExit { exit_code } => {
            app.exit(exit_code);
        }
        BeginShutdown::UpdaterRestartInProgress => {
            tracing::debug!("app shutdown request ignored while updater restart is in progress");
        }
    }
}

pub(crate) fn on_exit_requested(app: &AppHandle, code: Option<i32>) -> ExitRequestedAction {
    let startup_failed = crate::desktop_instance::has_startup_failure(app);
    let Some(shutdown) = app_shutdown_state(app) else {
        if !startup_failed && code != Some(TAURI_RESTART_EXIT_CODE) {
            tracing::error!("app shutdown state is not managed during ExitRequested");
        }
        return ExitRequestedAction::AllowExit;
    };
    match shutdown.on_exit_requested(code, startup_failed) {
        ExitRequestDecision::AllowStartupFailureExit
        | ExitRequestDecision::AllowUpdaterRestart
        | ExitRequestDecision::AllowReadyExit => {
            crate::sharing_awake::set_enabled(false);
            ExitRequestedAction::AllowExit
        }
        ExitRequestDecision::StartDrain(ticket) => {
            start_app_drain(app, shutdown, ticket);
            ExitRequestedAction::PreventExit
        }
        ExitRequestDecision::PreventWhileDraining { attempt } => {
            tracing::debug!(
                attempt,
                "prevented exit while app shutdown drain is still active"
            );
            ExitRequestedAction::PreventExit
        }
    }
}

fn start_app_drain(app: &AppHandle, shutdown: AppShutdown, ticket: DrainTicket) {
    crate::desktop_instance::notify_closing(app);
    crate::sharing_awake::set_enabled(false);
    if let Some(state) = app.try_state::<crate::AppState>() {
        state.cancel_startup_retry();
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let stop_handle = handle.clone();
        let stop_managed_node = async move {
            match stop_handle.try_state::<crate::AppState>() {
                Some(state) => crate::commands::stop_node_for_app_shutdown(&state).await,
                None => Ok(ManagedNodeStopOutcome::StoppedCleanly),
            }
        };
        let alive_handle = handle.clone();
        let check_child_alive = move || async move {
            match alive_handle.try_state::<crate::AppState>() {
                Some(state) => state.node.lock().await.is_running(),
                None => false,
            }
        };
        let exit_handle = handle.clone();
        let failure_handle = handle.clone();
        let result = run_supervised_drain(
            shutdown,
            ticket,
            stop_managed_node,
            check_child_alive,
            || crate::sharing_awake::set_enabled(false),
            move |code| exit_handle.exit(code),
            move |message| surface_shutdown_failure(&failure_handle, message),
        )
        .await;
        match result {
            DrainResult::ReadyToExit { exit_code, outcome } => {
                tracing::debug!(exit_code, ?outcome, "supervised app shutdown completed");
            }
            DrainResult::Failed {
                error,
                child_still_running,
            } => {
                tracing::debug!(
                    child_still_running,
                    %error,
                    "supervised app shutdown left ARC open for retry"
                );
            }
            DrainResult::Superseded => {
                tracing::debug!("supervised app shutdown result was superseded");
            }
        }
    });
}

fn surface_shutdown_failure(app: &AppHandle, message: &str) {
    let _ = app.emit(SHUTDOWN_ERROR_EVENT, message);
    let handle = app.clone();
    let dialog_message = message.to_owned();
    let dispatch = app.run_on_main_thread(move || {
        handle
            .dialog()
            .message(&dialog_message)
            .title(SHUTDOWN_ERROR_DIALOG_TITLE)
            .kind(MessageDialogKind::Error)
            .show(|_| {});
    });
    if let Err(error) = dispatch {
        tracing::error!(
            %error,
            shutdown_error = %message,
            "could not dispatch native shutdown failure dialog to main thread"
        );
    }
}
