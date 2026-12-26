//! A new source follows the group keyboard target immediately. Only explicit
//! pointer use ends its independent native cursor.
use super::*;

impl Router {
    /// Whether first-use arbitration is still pending for this group incarnation.
    pub fn fresh_join_pending(&self) -> bool {
        self.fresh_join
    }

    /// Explicit group membership replacement (not transport reconnection).
    pub fn begin_group_join(&mut self) {
        self.local_click_cancel();
        self.local_click = Default::default();
        self.pending_focus_entry = None;
        self.cancel_system_clip_motion();
        self.forget_edge_pressure();
        self.gap_cancel();
        self.dnd_abort("joining a device group");
        self.island();
        getrandom::fill(&mut self.session).expect("routing session entropy");
        self.last_pointer_source = None;
        self.focus_joined = false;
        self.fresh_join = true;
        self.focus_scope = None;
        self.epoch = 0;
        self.claim = self.me();
        self.rejoin = false;
        self.focus_lock = None;
        self.set_owner_pointer_locked(false);
        self.lock_escape_sources.clear();
        self.lock_escape_keys.clear();
        self.last_lock_escape = false;
        self.lock_escape_target = None;
        self.entry_protection = Default::default();
        self.peers.clear();
        self.push_focus_status();
    }

    // A current holder may predate this keyboard. It can receive admitted I0
    // input even when its claim still names the old source session. Never relax
    // the proof for the target itself, FocusEnter or incoming input.
    pub(super) fn can_follow(&self, scope: Option<&FocusScope>, holder: DeviceId) -> bool {
        if self.fresh_join && holder != self.me() {
            return self
                .peers
                .get(&holder)
                .and_then(|p| p.session)
                .is_some_and(|session| scope.is_some_and(|s| s.members.contains(&(holder, session))));
        }
        self.scope_allows(scope, holder)
    }

    pub(super) fn follow_focus(&mut self, epoch: u64, holder: DeviceId) {
        if !self.fresh_join {
            self.become_source(epoch, holder);
            return;
        }
        self.follow_keyboard(epoch, holder);
    }

    pub(super) fn follow_keyboard(&mut self, epoch: u64, holder: DeviceId) {
        if self.holder != holder && !self.keyboard_local() {
            self.cancel_caps();
        }
        self.holder = holder;
        self.epoch = epoch;
        self.rejoin = false;
        self.enter_due = None;
        self.unconfirmed_since = None;
        self.publish_lock_escape();
        self.retarget_modifiers();
        self.push_focus_status();
    }

    pub(super) fn fresh_join_local_input(&mut self, ev: &CapturedEvent) {
        if self.fresh_join || self.paused || !Self::is_join_activity(&ev.event) {
            return;
        }
        let missing = self.peers.iter().any(|(id, p)| {
            p.connected
                && p.focus_ready
                && p.sharing
                && p.session.is_some_and(|s| {
                    self.focus_scope
                        .as_ref()
                        .is_none_or(|scope| !scope.members.contains(&(*id, s)))
                })
        });
        if !missing
            || self.epoch == 0
            || !self.input_ready(self.claim)
            || self.layout.source_requires_target(self.claim)
            || (self.claim != self.holder && self.hidden_device(self.claim))
        {
            return;
        }
        // A restarted holder has already caused the old source to island,
        // either on disconnect or on receiving its new session. Preserve that
        // recovery position; input must not send focus back to the old holder.
        if self.holder == self.me() && self.claim != self.me() {
            self.fresh_join = true;
            self.reclaim_focus(None);
            return;
        }
        let scope = self.new_focus_scope();
        let msg = ControlMsg::FocusResume {
            epoch: self.epoch,
            holder: self.claim,
            scope: scope.clone(),
        };
        self.diagnostic_log(
            line!(),
            "fresh join: other input resumes existing group pointer",
            self.epoch,
        );
        tracing::info!(epoch = self.epoch, holder = ?self.claim, "fresh join: other input resumes existing group pointer");
        self.broadcast(Message::Control(msg));
        self.receive_focus_resume(self.me(), self.epoch, self.claim, scope);
    }

    fn is_join_activity(event: &InputEvent) -> bool {
        match event {
            InputEvent::PointerDelta { dx, dy } | InputEvent::RawPointerDelta { dx, dy } => *dx != 0.0 || *dy != 0.0,
            InputEvent::Key { pressed, .. } | InputEvent::Button { pressed, .. } => *pressed,
            InputEvent::Scroll { dx, dy, .. } => *dx != 0.0 || *dy != 0.0,
            InputEvent::Gesture(g) => !g.ends(),
            InputEvent::TouchpadSample(_) | InputEvent::TouchpadBoundary => false,
        }
    }

    pub(super) fn receive_focus_resume(&mut self, from: DeviceId, epoch: u64, holder: DeviceId, scope: FocusScope) {
        let sender = if from == self.me() {
            Some(self.session)
        } else {
            self.peers.get(&from).and_then(|p| p.session)
        };
        if self.paused || self.layout.source_requires_target(holder)
            || (holder != self.holder && self.hidden_device(holder))
            || self.locked_device().is_some_and(|d| d != holder) || (epoch, holder) != (self.epoch, self.claim)
            || !sender.is_some_and(|s| scope.members.contains(&(from, s)))
            || !self.scope_allows(Some(&scope), holder)
            // A fresh holder cannot be resurrected by sources still naming its
            // previous incarnation. They must use normal disconnect recovery.
            || (self.fresh_join && holder == self.me())
        {
            return;
        }
        // 0.3.7 sends this even for ordinary movement. Accept the scope
        // for keyboard routing without ever parking an independent cursor.
        self.focus_joined = true;
        self.focus_scope = Some(scope);
        if holder != self.me() && self.input_ready(holder) {
            self.follow_focus(epoch, holder);
        }
        if holder == self.me() {
            self.send_game_state(from);
        }
    }
}
