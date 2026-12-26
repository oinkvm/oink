//! A fence belongs to one authenticated, bidirectional I0 attachment. Echoing
//! the target's latest fence prevents a delayed request from crossing unlock,
//! without comparing clocks. LockAck is an ordering barrier, not a lock result.
use super::*;
use crate::auto_unlock::lock::Permit;
use std::sync::atomic::AtomicBool;

impl Pair {
    pub(super) fn clear_lock_session(&mut self) {
        self.local_fence = None;
        self.remote_fence = None;
        self.wait_lock_ack = false;
        self.legacy_barrier = None;
    }

    fn supports_lock(&self) -> bool {
        self.attached
            && self
                .admission
                .as_ref()
                .is_some_and(|a| a.agreement.contains("oink.sync-lock/1"))
            && self.closed_stream().is_none()
    }
}

impl Driver {
    pub(super) fn revoke_lock(&mut self) {
        if let Some((_, permit)) = self.lock_pending.take() {
            permit.revoke();
        }
    }

    pub(super) fn issue_lock_fence(&mut self, peer: DeviceId, wait: bool) {
        if self.paused || self.update_hold.is_some() || self.environment.system_sleeping {
            return;
        }
        let pair = &self.pairs[&peer];
        if !pair.supports_lock() {
            // A third, older machine can already send sync/entry unlocks. Only
            // use its existing read-only query to drain in-flight I0 traffic.
            // Reserve 11xx for this purpose. Its boolean never authorizes input.
            if wait
                && pair.attached
                && pair.closed_stream().is_none()
                && pair
                    .admission
                    .as_ref()
                    .is_some_and(|a| a.agreement.contains("oink.auto-unlock/1"))
            {
                let epoch = crate::auto_unlock::sync::next_edge_epoch() | (3u64 << 62);
                let pair = self.pairs.get_mut(&peer).unwrap();
                pair.legacy_barrier = Some(epoch);
                self.send_from(peer, Message::Control(ControlMsg::UnlockQuery { epoch }), None);
            }
            return;
        }
        let epoch = crate::auto_unlock::sync::next_edge_epoch();
        let pair = self.pairs.get_mut(&peer).unwrap();
        pair.local_fence = Some((epoch, oink_input::lock_activity::generation()));
        pair.wait_lock_ack = wait;
        self.send_from(peer, Message::Control(ControlMsg::LockFence { epoch }), None);
    }

    pub(super) fn lock_state_changed(&mut self, locked: Option<bool>) {
        let synced = self.lock_pending.as_ref().is_some_and(|(_, p)| p.recent());
        if locked.is_some() {
            self.revoke_lock();
        } else if let Some((_, p)) = &self.lock_pending {
            // A transient unknown between the native request and observed lock
            // must still require a barrier on the eventual confirmed lock.
            p.revoke();
        }
        let mut renew = Vec::new();
        for (&peer, pair) in &mut self.pairs {
            pair.local_fence = None;
            // An indeterminate observation cannot remove an ordering barrier.
            if let Some(locked) = locked {
                let wait = locked && (synced || pair.wait_lock_ack || pair.legacy_barrier.is_some());
                pair.legacy_barrier = None;
                pair.wait_lock_ack = false;
                renew.push((peer, wait));
            }
        }
        for (peer, wait) in renew {
            self.issue_lock_fence(peer, wait);
        }
    }

    fn cancel_old_unlocks(&mut self) {
        self.auto_unlock.cancel();
        self.sync_unlock.cancel();
        if let Some((valid, _)) = self.local_unlock_admission.take() {
            valid.store(false, Ordering::Release);
        }
        // Main commands already handed to the pool must also recheck
        // their permit after taking the unlock operation mutex.
        self.unlock_valid.store(false, Ordering::Release);
        self.unlock_valid = Arc::new(AtomicBool::new(true));
    }

    pub(super) fn broadcast_lock(&mut self, at: Instant) {
        if self.paused
            || self.update_hold.is_some()
            || self.environment.system_sleeping
            || self.session_locked != Some(true)
            || at.elapsed() > Duration::from_secs(2)
        {
            return;
        }
        let destinations: Vec<_> = self
            .pairs
            .iter_mut()
            .filter(|(_, p)| p.supports_lock() && matches!(p.os, Some(Os::Windows | Os::MacOS)))
            .filter_map(|(&peer, p)| {
                let (epoch, issued) = p.remote_fence?;
                if issued > at {
                    return None;
                }
                p.remote_fence = None;
                Some((peer, epoch))
            })
            .collect();
        if !destinations.is_empty() {
            self.cancel_old_unlocks();
            for peer in self.pairs.keys().copied().collect::<Vec<_>>() {
                self.issue_lock_fence(peer, true);
            }
        }
        for (peer, epoch) in destinations {
            self.send_from(peer, Message::Control(ControlMsg::SyncLock { epoch }), None);
        }
    }

    pub(super) fn block_old_unlock(&self, peer: DeviceId) -> bool {
        self.lock_pending.as_ref().is_some_and(|(_, p)| p.recent())
            || self
                .pairs
                .get(&peer)
                .is_some_and(|p| p.wait_lock_ack || p.legacy_barrier.is_some())
    }

    pub(super) fn receive_lock_control(&mut self, peer: DeviceId, control: &ControlMsg) {
        if self.environment.system_sleeping || !self.pairs[&peer].supports_lock() {
            return;
        }
        let pair = self.pairs.get_mut(&peer).unwrap();
        match *control {
            ControlMsg::LockFence { epoch } => {
                pair.remote_fence = Some((epoch, Instant::now()));
                self.send_from(peer, Message::Control(ControlMsg::LockAck { epoch }), None);
            }
            ControlMsg::LockAck { epoch } => {
                if pair.local_fence.is_some_and(|(sent, _)| sent == epoch) {
                    pair.wait_lock_ack = false;
                }
            }
            ControlMsg::SyncLock { epoch } => {
                let generation = oink_input::lock_activity::generation();
                if !matches!(pair.os, Some(Os::Windows | Os::MacOS))
                    || pair.local_fence != Some((epoch, generation))
                    || self.session_locked != Some(false)
                    || self.lock_pending.as_ref().is_some_and(|(_, p)| p.recent())
                {
                    return;
                }
                pair.local_fence = None;
                self.cancel_old_unlocks();
                let permit = Permit::new(generation);
                self.lock_pending = Some((peer, permit.clone()));
                let _ = self.main.send(MainCommand::SyncLock {
                    permit,
                    safety: self.input_safety,
                });
                // A future explicit edge still needs a ticket after an OS refusal.
                self.issue_lock_fence(peer, false);
            }
            _ => unreachable!("only lock controls"),
        }
    }
}
