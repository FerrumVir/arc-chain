use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupRetryPhase {
    Idle,
    Active,
    SuspendedForUpdate,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupRetrySignal {
    Running { generation: u64 },
    Suspended,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StartupRetrySuspendToken {
    generation: u64,
    was_active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoopDirective {
    Run,
    Cancel,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AttemptOutcome<T> {
    Completed(T),
    Suspended,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitOutcome {
    Due,
    Suspended,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterruptKind {
    Suspended,
    Cancelled,
}

#[derive(Debug)]
struct StartupRetryInner {
    phase: StartupRetryPhase,
    generation: u64,
    active_guard_generation: Option<u64>,
    suspended: Option<StartupRetrySuspendToken>,
}

pub(crate) struct StartupRetryController {
    inner: Mutex<StartupRetryInner>,
    signals: watch::Sender<StartupRetrySignal>,
}

pub(crate) struct StartupRetryGuard {
    controller: Arc<StartupRetryController>,
    guard_generation: u64,
    signal_rx: watch::Receiver<StartupRetrySignal>,
}

impl StartupRetryController {
    pub(crate) fn new() -> Self {
        let (signals, _) = watch::channel(StartupRetrySignal::Running { generation: 0 });
        Self {
            inner: Mutex::new(StartupRetryInner {
                phase: StartupRetryPhase::Idle,
                generation: 0,
                active_guard_generation: None,
                suspended: None,
            }),
            signals,
        }
    }

    pub(crate) fn try_arm(self: &Arc<Self>) -> Option<StartupRetryGuard> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.active_guard_generation.is_some() {
            return None;
        }
        match inner.phase {
            StartupRetryPhase::Cancelled | StartupRetryPhase::Active => None,
            StartupRetryPhase::Idle => {
                inner.generation = inner.generation.saturating_add(1);
                let generation = inner.generation;
                inner.phase = StartupRetryPhase::Active;
                inner.active_guard_generation = Some(generation);
                self.signals
                    .send_replace(StartupRetrySignal::Running { generation });
                let mut signal_rx = self.signals.subscribe();
                signal_rx.borrow_and_update();
                Some(StartupRetryGuard {
                    controller: Arc::clone(self),
                    guard_generation: generation,
                    signal_rx,
                })
            }
            StartupRetryPhase::SuspendedForUpdate => {
                let generation = inner.generation;
                inner.active_guard_generation = Some(generation);
                if let Some(token) = inner.suspended.as_mut() {
                    token.was_active = true;
                }
                self.signals.send_replace(StartupRetrySignal::Suspended);
                let mut signal_rx = self.signals.subscribe();
                signal_rx.borrow_and_update();
                Some(StartupRetryGuard {
                    controller: Arc::clone(self),
                    guard_generation: generation,
                    signal_rx,
                })
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn is_active(&self) -> bool {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.phase == StartupRetryPhase::Active && inner.active_guard_generation.is_some()
    }

    pub(crate) fn active_generation(&self) -> Option<u64> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (inner.phase == StartupRetryPhase::Active && inner.active_guard_generation.is_some())
            .then_some(inner.generation)
    }

    pub(crate) fn suspend_for_update(&self) -> Option<StartupRetrySuspendToken> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match inner.phase {
            StartupRetryPhase::Cancelled | StartupRetryPhase::SuspendedForUpdate => None,
            StartupRetryPhase::Idle | StartupRetryPhase::Active => {
                let was_active = inner.phase == StartupRetryPhase::Active
                    && inner.active_guard_generation.is_some();
                inner.generation = inner.generation.saturating_add(1);
                let generation = inner.generation;
                let token = StartupRetrySuspendToken {
                    generation,
                    was_active,
                };
                inner.phase = StartupRetryPhase::SuspendedForUpdate;
                inner.suspended = Some(token);
                self.signals.send_replace(StartupRetrySignal::Suspended);
                Some(token)
            }
        }
    }

    pub(crate) fn suspend_for_update_if_active_generation(
        &self,
        expected_generation: u64,
    ) -> Option<StartupRetrySuspendToken> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.phase != StartupRetryPhase::Active
            || inner.active_guard_generation.is_none()
            || inner.generation != expected_generation
        {
            return None;
        }
        inner.generation = inner.generation.saturating_add(1);
        let generation = inner.generation;
        let token = StartupRetrySuspendToken {
            generation,
            was_active: true,
        };
        inner.phase = StartupRetryPhase::SuspendedForUpdate;
        inner.suspended = Some(token);
        self.signals.send_replace(StartupRetrySignal::Suspended);
        Some(token)
    }

    pub(crate) fn restore_after_update_abort(&self, autostart_allowed: bool) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(token) = inner.suspended else {
            return false;
        };
        self.restore_locked(&mut inner, token, autostart_allowed)
    }

    pub(crate) fn restore_token_after_failed_prepare(
        &self,
        token: StartupRetrySuspendToken,
        autostart_allowed: bool,
    ) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.restore_locked(&mut inner, token, autostart_allowed)
    }

    fn restore_locked(
        &self,
        inner: &mut StartupRetryInner,
        token: StartupRetrySuspendToken,
        autostart_allowed: bool,
    ) -> bool {
        if inner.phase != StartupRetryPhase::SuspendedForUpdate {
            return false;
        }
        let Some(current) = inner.suspended else {
            return false;
        };
        if current.generation != token.generation || inner.generation != token.generation {
            return false;
        }
        let current = inner.suspended.take().expect("checked suspended token");
        if current.was_active && inner.active_guard_generation.is_some() {
            if autostart_allowed {
                inner.generation = inner.generation.saturating_add(1);
                let generation = inner.generation;
                inner.phase = StartupRetryPhase::Active;
                self.signals
                    .send_replace(StartupRetrySignal::Running { generation });
                return true;
            }
            inner.generation = inner.generation.saturating_add(1);
            inner.phase = StartupRetryPhase::Cancelled;
            self.signals.send_replace(StartupRetrySignal::Cancelled);
            return false;
        }
        inner.phase = StartupRetryPhase::Idle;
        false
    }

    pub(crate) fn commit_update_handoff(&self) {
        self.cancel();
    }

    pub(crate) fn cancel(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.generation = inner.generation.saturating_add(1);
        inner.phase = StartupRetryPhase::Cancelled;
        inner.suspended = None;
        self.signals.send_replace(StartupRetrySignal::Cancelled);
    }

    fn release_guard(&self, guard_generation: u64) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.active_guard_generation != Some(guard_generation) {
            return;
        }
        inner.active_guard_generation = None;
        match inner.phase {
            StartupRetryPhase::Active => {
                inner.phase = StartupRetryPhase::Idle;
            }
            StartupRetryPhase::SuspendedForUpdate => {
                if let Some(token) = inner.suspended.as_mut() {
                    token.was_active = false;
                }
            }
            StartupRetryPhase::Idle | StartupRetryPhase::Cancelled => {}
        }
    }

    #[cfg(test)]
    fn phase(&self) -> StartupRetryPhase {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .phase
    }

    #[cfg(test)]
    fn generation(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .generation
    }
}

impl Default for StartupRetryController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for StartupRetryGuard {
    fn drop(&mut self) {
        self.controller.release_guard(self.guard_generation);
    }
}

impl StartupRetryGuard {
    pub(crate) async fn wait_until_running(&mut self) -> LoopDirective {
        loop {
            let signal = *self.signal_rx.borrow_and_update();
            match signal {
                StartupRetrySignal::Running { .. } => return LoopDirective::Run,
                StartupRetrySignal::Cancelled => return LoopDirective::Cancel,
                StartupRetrySignal::Suspended => {
                    if self.signal_rx.changed().await.is_err() {
                        return LoopDirective::Cancel;
                    }
                }
            }
        }
    }

    async fn wait_for_interrupt(&mut self, run_generation: u64) -> InterruptKind {
        loop {
            let signal = *self.signal_rx.borrow_and_update();
            match signal {
                StartupRetrySignal::Cancelled => return InterruptKind::Cancelled,
                StartupRetrySignal::Suspended => return InterruptKind::Suspended,
                StartupRetrySignal::Running { generation } if generation != run_generation => {
                    return InterruptKind::Suspended;
                }
                StartupRetrySignal::Running { .. } => {
                    if self.signal_rx.changed().await.is_err() {
                        return InterruptKind::Cancelled;
                    }
                }
            }
        }
    }

    pub(crate) async fn run_cancellable<F, T>(&mut self, attempt: F) -> AttemptOutcome<T>
    where
        F: Future<Output = T>,
    {
        let run_generation = match *self.signal_rx.borrow_and_update() {
            StartupRetrySignal::Running { generation } => generation,
            StartupRetrySignal::Suspended => return AttemptOutcome::Suspended,
            StartupRetrySignal::Cancelled => return AttemptOutcome::Cancelled,
        };
        tokio::select! {
            biased;
            interrupt = self.wait_for_interrupt(run_generation) => match interrupt {
                InterruptKind::Suspended => AttemptOutcome::Suspended,
                InterruptKind::Cancelled => AttemptOutcome::Cancelled,
            },
            result = attempt => AttemptOutcome::Completed(result),
        }
    }

    pub(crate) async fn wait_delay(
        &mut self,
        wakes: &mut watch::Receiver<u64>,
        delay: Duration,
        wake_deadline: fn(tokio::time::Instant, tokio::time::Instant) -> tokio::time::Instant,
    ) -> WaitOutcome {
        let run_generation = match *self.signal_rx.borrow_and_update() {
            StartupRetrySignal::Running { generation } => generation,
            StartupRetrySignal::Suspended => return WaitOutcome::Suspended,
            StartupRetrySignal::Cancelled => return WaitOutcome::Cancelled,
        };
        let mut due = tokio::time::Instant::now() + delay;
        let mut wakes_open = true;
        loop {
            tokio::select! {
                biased;
                interrupt = self.wait_for_interrupt(run_generation) => {
                    return match interrupt {
                        InterruptKind::Suspended => WaitOutcome::Suspended,
                        InterruptKind::Cancelled => WaitOutcome::Cancelled,
                    };
                }
                _ = tokio::time::sleep_until(due) => return WaitOutcome::Due,
                changed = wakes.changed(), if wakes_open => {
                    if changed.is_ok() {
                        due = wake_deadline(due, tokio::time::Instant::now());
                    } else {
                        wakes_open = false;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn explicit_cancel_before_arm_prevents_arming_and_activation() {
        let controller = Arc::new(StartupRetryController::new());
        assert_eq!(controller.phase(), StartupRetryPhase::Idle);
        assert!(!controller.is_active());
        assert_eq!(controller.active_generation(), None);

        controller.cancel();
        assert_eq!(controller.phase(), StartupRetryPhase::Cancelled);
        assert!(controller.try_arm().is_none());
        assert!(!controller.is_active());
        assert_eq!(controller.active_generation(), None);
        assert!(controller.suspend_for_update().is_none());
        assert!(!controller.restore_after_update_abort(true));
    }

    #[test]
    fn abort_restores_only_prior_active_retry_and_stale_generation_cannot_restart() {
        let controller = Arc::new(StartupRetryController::new());
        let idle_token = controller.suspend_for_update().expect("idle suspend token");
        assert_eq!(controller.phase(), StartupRetryPhase::SuspendedForUpdate);
        assert!(!controller.is_active());
        assert!(!controller.restore_after_update_abort(true));
        assert_eq!(controller.phase(), StartupRetryPhase::Idle);
        assert!(!controller.is_active());

        let guard = controller.try_arm().expect("arm after idle abort");
        assert!(controller.is_active());
        let first_gen = controller.active_generation().expect("active generation");
        assert!(controller.try_arm().is_none());

        assert!(controller
            .suspend_for_update_if_active_generation(first_gen.saturating_add(1))
            .is_none());
        assert!(controller.is_active());

        let first_token = controller
            .suspend_for_update_if_active_generation(first_gen)
            .expect("matching suspend");
        assert!(!controller.is_active());
        assert_eq!(controller.active_generation(), None);
        assert!(
            controller.suspend_for_update().is_none(),
            "a second prepare must not overwrite the existing suspended token"
        );
        assert!(!controller.restore_token_after_failed_prepare(idle_token, true));
        assert_eq!(controller.phase(), StartupRetryPhase::SuspendedForUpdate);

        assert!(controller.restore_after_update_abort(true));
        assert!(controller.is_active());
        let resumed_gen = controller.active_generation().expect("resumed generation");
        assert!(resumed_gen > first_gen);
        assert!(!controller.restore_token_after_failed_prepare(first_token, true));

        let second_token = controller
            .suspend_for_update_if_active_generation(resumed_gen)
            .expect("second suspend");
        controller.cancel();
        assert_eq!(controller.phase(), StartupRetryPhase::Cancelled);
        assert!(!controller.is_active());
        assert!(!controller.restore_after_update_abort(true));
        assert!(!controller.restore_token_after_failed_prepare(second_token, true));
        assert!(!controller.restore_token_after_failed_prepare(first_token, true));
        assert_eq!(controller.phase(), StartupRetryPhase::Cancelled);
        drop(guard);
        assert_eq!(controller.phase(), StartupRetryPhase::Cancelled);
    }

    #[test]
    fn arming_while_suspended_upgrades_token_and_restores_on_abort() {
        let controller = Arc::new(StartupRetryController::new());
        let _token = controller.suspend_for_update().expect("suspend before arm");
        let guard = controller.try_arm().expect("arm while suspended");
        assert!(!controller.is_active());
        assert_eq!(controller.phase(), StartupRetryPhase::SuspendedForUpdate);
        assert!(controller.restore_after_update_abort(true));
        assert!(controller.is_active());
        drop(guard);
        assert!(!controller.is_active());
        assert_eq!(controller.phase(), StartupRetryPhase::Idle);
    }

    #[test]
    fn exhaustive_state_transition_model_preserves_lifecycle_invariants() {
        #[derive(Clone, Copy, Debug)]
        enum Action {
            TryArm,
            DropGuard,
            Suspend,
            SuspendMatching,
            RestoreAllowed,
            RestoreDisallowed,
            RestoreStaleToken,
            CommitHandoff,
            Cancel,
        }

        const ACTIONS: [Action; 9] = [
            Action::TryArm,
            Action::DropGuard,
            Action::Suspend,
            Action::SuspendMatching,
            Action::RestoreAllowed,
            Action::RestoreDisallowed,
            Action::RestoreStaleToken,
            Action::CommitHandoff,
            Action::Cancel,
        ];

        fn run_sequence(steps: &[Action]) {
            let controller = Arc::new(StartupRetryController::new());
            let mut guard: Option<StartupRetryGuard> = None;
            let mut ever_cancelled = false;
            let mut had_active_before_suspend = false;
            let mut suspended = false;
            let mut stale_tokens: Vec<StartupRetrySuspendToken> = Vec::new();
            let mut last_generation = controller.generation();

            for &action in steps {
                match action {
                    Action::TryArm => {
                        let armed = controller.try_arm();
                        if ever_cancelled || guard.is_some() {
                            assert!(armed.is_none(), "{steps:?}");
                        } else {
                            let new_guard = armed.expect("unarmed non-cancelled controller arms");
                            if suspended {
                                had_active_before_suspend = true;
                            }
                            guard = Some(new_guard);
                        }
                    }
                    Action::DropGuard => {
                        if guard.take().is_some() && suspended {
                            had_active_before_suspend = false;
                        }
                    }
                    Action::Suspend => {
                        let token = controller.suspend_for_update();
                        if ever_cancelled || suspended {
                            assert!(token.is_none(), "{steps:?}");
                        } else {
                            let token =
                                token.expect("unsuspended non-cancelled controller suspends");
                            had_active_before_suspend = guard.is_some();
                            assert_eq!(token.was_active, had_active_before_suspend, "{steps:?}");
                            suspended = true;
                            stale_tokens.push(token);
                        }
                    }
                    Action::SuspendMatching => {
                        let active_gen = controller.active_generation();
                        let query = active_gen.unwrap_or(last_generation);
                        let token = controller.suspend_for_update_if_active_generation(query);
                        if active_gen.is_some() {
                            let token = token.expect("matching active generation suspends");
                            assert!(token.was_active, "{steps:?}");
                            had_active_before_suspend = true;
                            suspended = true;
                            stale_tokens.push(token);
                        } else {
                            assert!(token.is_none(), "{steps:?}");
                        }
                    }
                    Action::RestoreAllowed => {
                        let restored = controller.restore_after_update_abort(true);
                        if !ever_cancelled
                            && suspended
                            && had_active_before_suspend
                            && guard.is_some()
                        {
                            assert!(restored, "{steps:?}");
                        } else {
                            assert!(!restored, "{steps:?}");
                        }
                        if !ever_cancelled && suspended {
                            suspended = false;
                            had_active_before_suspend = false;
                        }
                    }
                    Action::RestoreDisallowed => {
                        let restored = controller.restore_after_update_abort(false);
                        assert!(!restored, "{steps:?}");
                        if !ever_cancelled && suspended {
                            if had_active_before_suspend && guard.is_some() {
                                ever_cancelled = true;
                            }
                            suspended = false;
                            had_active_before_suspend = false;
                        }
                    }
                    Action::RestoreStaleToken => {
                        if let Some(&token) = stale_tokens.first() {
                            if token.generation != controller.generation()
                                || !suspended
                                || ever_cancelled
                            {
                                assert!(
                                    !controller.restore_token_after_failed_prepare(token, true),
                                    "{steps:?}"
                                );
                            }
                        }
                    }
                    Action::CommitHandoff => {
                        controller.commit_update_handoff();
                        ever_cancelled = true;
                        suspended = false;
                        had_active_before_suspend = false;
                    }
                    Action::Cancel => {
                        controller.cancel();
                        ever_cancelled = true;
                        suspended = false;
                        had_active_before_suspend = false;
                    }
                }

                let current_generation = controller.generation();
                assert!(current_generation >= last_generation, "{steps:?}");
                last_generation = current_generation;

                if ever_cancelled {
                    assert_eq!(
                        controller.phase(),
                        StartupRetryPhase::Cancelled,
                        "{steps:?}"
                    );
                    assert!(!controller.is_active(), "{steps:?}");
                    assert_eq!(controller.active_generation(), None, "{steps:?}");
                } else if suspended {
                    assert_eq!(
                        controller.phase(),
                        StartupRetryPhase::SuspendedForUpdate,
                        "{steps:?}"
                    );
                    assert!(!controller.is_active(), "{steps:?}");
                    assert_eq!(controller.active_generation(), None, "{steps:?}");
                } else if guard.is_some() {
                    assert_eq!(controller.phase(), StartupRetryPhase::Active, "{steps:?}");
                    assert!(controller.is_active(), "{steps:?}");
                    assert_eq!(
                        controller.active_generation(),
                        Some(current_generation),
                        "{steps:?}"
                    );
                } else {
                    assert_eq!(controller.phase(), StartupRetryPhase::Idle, "{steps:?}");
                    assert!(!controller.is_active(), "{steps:?}");
                    assert_eq!(controller.active_generation(), None, "{steps:?}");
                }
            }
        }

        let mut sequence = Vec::with_capacity(4);
        fn explore(depth: usize, sequence: &mut Vec<Action>) {
            if !sequence.is_empty() {
                run_sequence(sequence);
            }
            if depth == 0 {
                return;
            }
            for &action in &ACTIONS {
                sequence.push(action);
                explore(depth - 1, sequence);
                sequence.pop();
            }
        }
        explore(4, &mut sequence);
    }

    #[tokio::test]
    async fn suspend_pauses_in_flight_attempt_and_abort_resumes_same_guard() {
        struct DropFlag(Arc<AtomicUsize>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let controller = Arc::new(StartupRetryController::new());
        let mut guard = controller.try_arm().expect("arm");
        let dropped = Arc::new(AtomicUsize::new(0));
        let flag = dropped.clone();

        let task = tokio::spawn(async move {
            let outcome = guard
                .run_cancellable(async move {
                    let _drop = DropFlag(flag);
                    std::future::pending::<()>().await
                })
                .await;
            assert_eq!(outcome, AttemptOutcome::Suspended);
            assert_eq!(guard.wait_until_running().await, LoopDirective::Run);
            let done = guard.run_cancellable(async { 42u32 }).await;
            assert_eq!(done, AttemptOutcome::Completed(42));
            guard
        });

        tokio::task::yield_now().await;
        let _token = controller.suspend_for_update().expect("suspend");
        tokio::task::yield_now().await;
        assert_eq!(dropped.load(Ordering::SeqCst), 1);
        assert!(!task.is_finished());

        assert!(controller.restore_after_update_abort(true));
        let guard = task.await.unwrap();
        assert!(controller.is_active());
        drop(guard);
        assert!(!controller.is_active());
    }

    #[tokio::test]
    async fn manual_cancel_or_handoff_while_suspended_exits_parked_guard() {
        for commit_handoff in [false, true] {
            let controller = Arc::new(StartupRetryController::new());
            let mut guard = controller.try_arm().expect("arm");
            let _token = controller.suspend_for_update().expect("suspend");
            let waiter = tokio::spawn(async move { guard.wait_until_running().await });
            tokio::task::yield_now().await;
            assert!(!waiter.is_finished());
            if commit_handoff {
                controller.commit_update_handoff();
            } else {
                controller.cancel();
            }
            assert_eq!(waiter.await.unwrap(), LoopDirective::Cancel);
            assert!(!controller.restore_after_update_abort(true));
            assert!(!controller.is_active());
        }
    }
}
