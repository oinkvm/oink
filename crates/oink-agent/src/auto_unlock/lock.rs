//! Global OS observations and a revocable, single-use lock request.
//! No credential, keyboard data or wall-clock timestamp goes on the wire.
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
const ACTIVITY: Duration = Duration::from_secs(5);
const CONFIRM: Duration = Duration::from_secs(5);
const QUEUE: Duration = Duration::from_secs(2);

fn manual(previous: Option<bool>, current: Option<bool>, age: Option<Duration>, lid: bool, own: bool) -> bool {
    previous == Some(false) && current == Some(true) && !lid && !own && age.is_some_and(|t| t <= ACTIVITY)
}

// Set before the asynchronous OS call, not upon confirmation: even an immediate
// notification must be attributed to the receiving device, never propagated.
static REQUESTED: Mutex<Option<Instant>> = Mutex::new(None);

/// Runs only on the platform observer. Do not infer a lock across RDP, startup,
/// an unknown sample or a console switch.
pub(crate) fn observe(
    node: &crate::node::Node,
    previous: Option<bool>,
    current: Option<bool>,
    closed_since: Option<Instant>,
) {
    let now = Instant::now();
    let mut marker = REQUESTED.lock().unwrap_or_else(|e| e.into_inner());
    let own = marker.is_some();
    if let Some(at) = *marker {
        if current == Some(true) {
            tracing::info!("synchronized lock confirmed");
            *marker = None;
        } else if now.saturating_duration_since(at) >= CONFIRM {
            tracing::warn!("synchronized lock not confirmed");
            *marker = None;
        }
    }
    drop(marker);
    if previous != Some(false)
        || current != Some(true)
        || node.profile() != crate::node::Profile::User
        || !node.settings().sync_lock_others
        || !super::platform_console_session()
    {
        return;
    }
    if manual(
        previous,
        current,
        oink_input::lock_activity::age(),
        // A laptop already in closed-display mode can still be locked by hand.
        closed_since.is_none_or(|t| now.saturating_duration_since(t) <= ACTIVITY)
            && oink_input::lock_activity::lid_closed(),
        own,
    ) && !super::platform_own_unlock()
        && let Ok(input) = node.input_thread()
    {
        input.send(crate::threads::input::InputCommand::SyncLockBroadcast { at: now });
    }
}

#[derive(Clone, Debug)]
pub struct Permit {
    at: Instant,
    valid: Arc<AtomicBool>,
    generation: u64,
}

impl Permit {
    pub(crate) fn new(generation: u64) -> Self {
        Self {
            at: Instant::now(),
            generation,
            valid: Arc::new(AtomicBool::new(true)),
        }
    }
    pub(crate) fn revoke(&self) {
        self.valid.store(false, Ordering::Release);
    }
    pub(crate) fn recent(&self) -> bool {
        self.at.elapsed() <= CONFIRM
    }
    fn consume(&self) -> bool {
        self.valid.swap(false, Ordering::AcqRel)
            && self.at.elapsed() <= QUEUE
            && self.generation == oink_input::lock_activity::generation()
    }
    pub(crate) fn execute(&self, native: &dyn oink_input::InputBackend, safety: oink_input::session_gate::InputSafety) {
        // Ordinary pool only. The input owner revoked pending queries before
        // enqueueing this ticket. Never race an ongoing credential transaction.
        let Ok(_guard) = super::OPERATION.try_lock() else {
            tracing::info!("synchronized lock skipped during credential transaction");
            return;
        };
        if native.session_locked() != Some(false) || !super::platform_console_session() {
            return;
        }
        #[cfg(windows)]
        if oink_winsvc::auto_unlock_status().is_ok_and(|status| {
            status.pending
                || matches!(
                    status.last_result,
                    oink_winsvc::AutoUnlockResult::Pending | oink_winsvc::AutoUnlockResult::Submitted
                )
        }) {
            tracing::info!("synchronized lock skipped during provider transaction");
            return;
        }
        if !native.input_safety().accepts(safety) || native.session_locked() != Some(false) || !self.consume() {
            return;
        }
        *REQUESTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        if let Err(error) = native.lock_workstation() {
            *REQUESTED.lock().unwrap_or_else(|e| e.into_inner()) = None;
            tracing::warn!(%error,"synchronized lock request failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_queue_permission_is_revocable_unique_and_expires() {
        let permit = Permit::new(oink_input::lock_activity::generation());
        assert!(!Permit::new(oink_input::lock_activity::generation().wrapping_add(1)).consume());
        permit.clone().revoke();
        assert!(!permit.consume());
        let permit = Permit::new(oink_input::lock_activity::generation());
        assert!(permit.consume());
        assert!(!permit.clone().consume());
        let mut permit = Permit::new(oink_input::lock_activity::generation());
        permit.at -= QUEUE + Duration::from_millis(1);
        assert!(!permit.consume());
    }
    #[test]
    fn only_recent_manual_locks_propagate() {
        let recent = Some(Duration::from_secs(5));
        assert!(manual(Some(false), Some(true), recent, false, false));
        assert!(!manual(
            Some(false),
            Some(true),
            Some(Duration::from_millis(5001)),
            false,
            false
        ));
        assert!(!manual(Some(false), Some(true), None, false, false));
        assert!(!manual(Some(false), Some(true), recent, true, false));
        assert!(!manual(Some(false), Some(true), recent, false, true));
        for states in [
            (None, Some(true)),
            (Some(true), Some(true)),
            (Some(false), None),
            (Some(true), Some(false)),
        ] {
            assert!(!manual(states.0, states.1, recent, false, false));
        }
    }
}
