//! Target motion is held as an unconsumed packet until the native FIFO barrier
//! completes. No speculative Router output (especially FocusEnter/DnD) escapes.
use super::*;
use crate::threads::inject::cursor::Snapshot;
use oink_input::cursor_reconciliation::{Decision, Reconciler};
use std::sync::mpsc::{Receiver, TryRecvError};

// Query cost is sub-microsecond in the read-only desktop measurements. Allow
// one 1 ms native-thread budget plus the 2 ms own-commit ambiguity grace. This
// is a routing deadline, not a promise that a stalled OS call can be cancelled.
pub(super) const MAX_WAIT: Duration = Duration::from_millis(3);
type Scope = (
    u64,
    DeviceId,
    bool,
    bool,
    u64,
    u64,
    usize,
    oink_input::session_gate::InputSafety,
);
#[derive(Default)]
pub(super) struct State {
    context: Option<Scope>,
    scope: u64,
    pub revision: u64,
    pub pending: Option<Pending>,
    reconcile: Reconciler,
    diagnostics: crate::diagnostics::cursor_reconciliation::State,
    late: Option<Receiver<Snapshot>>,
}
pub(super) struct Pending {
    pub(super) peer: DeviceId,
    source: Option<DeviceId>,
    message: Message,
    pub(super) scope: u64,
    revision: u64,
    pub(super) read: Receiver<Snapshot>,
    pub retry: Option<Instant>,
    pub at: Instant,
    time: Option<CaptureTime>,
    report: Option<crate::telemetry::Stamp>,
    pub(super) arrival: Option<(DeviceId, CaptureTime, Instant, bool)>,
    game_escape: bool,
}
pub(super) fn pointer_motion(message: &Message, include_relative: bool) -> bool {
    fn input(msg: &InputMsg, include_relative: bool) -> bool {
        match msg {
            InputMsg::Motion { .. } => true,
            InputMsg::RelativeMotion { .. } => include_relative,
            InputMsg::Forwarded { msg, .. } => input(msg, include_relative),
            _ => false,
        }
    }
    match message {
        Message::Input(msg) | Message::TimedInput { input: msg, .. } => input(msg, include_relative),
        _ => false,
    }
}
// Fold wire increments before routing or issuing another native FIFO read. Game
// datagrams carry cumulative coordinates and must retain their generation logic.
fn merge_motion(head: &mut InputMsg, next: &InputMsg) -> bool {
    match (head, next) {
        (InputMsg::Motion { seq, dx, dy }, InputMsg::Motion { seq: s, dx: x, dy: y }) => {
            *seq = *s;
            *dx += x;
            *dy += y;
            true
        }
        (
            InputMsg::Forwarded { origin, hops, msg },
            InputMsg::Forwarded {
                origin: o,
                hops: h,
                msg: m,
            },
        ) if origin == o && hops == h => merge_motion(msg, m),
        _ => false,
    }
}
impl State {
    pub(super) fn read_deadline(&self) -> Option<Instant> {
        // The native owner wakes us when the preceding timed-out read finishes.
        self.pending
            .as_ref()
            .filter(|_| self.late.is_none())
            .map(|p| p.at + MAX_WAIT)
    }
}
impl Driver {
    pub(super) fn read_pending_motion(&mut self) -> bool {
        let Some(pending) = self.cursor.pending.as_mut() else {
            return false;
        };
        let Message::Input(head) = &mut pending.message else {
            return false;
        };
        let peer = pending.peer;
        let Some(pair) = self.pairs.get_mut(&peer) else {
            return false;
        };
        let Some((stream, _)) = &mut pair.inbound else {
            return false;
        };
        let Some(admission) = &pair.admission else { return false };
        if pending.game_escape || pair.lookahead.is_some() || !pair.attached || pending.scope != self.cursor.scope {
            return false;
        }
        let (bytes, at) = match stream.take_timed() {
            Ok(Some(frame)) => frame,
            Ok(None) => return false,
            Err(_) => {
                self.cursor.pending = None;
                self.fault(peer, Which::Inbound, false, StreamCode::None);
                return false;
            }
        };
        if let Ok(wire::Decoded::Packet(packet)) = wire::decode(&bytes, admission, false) {
            if pointer_motion(&packet, false) && self.inject.discard_source_motion() {
                return true;
            }
            let (input, time) = match &packet {
                Message::Input(input) => (Some(input), None),
                Message::TimedInput { input, time } => (Some(input), Some(*time)),
                _ => (None, None),
            };
            if let Some(input) = input
                && merge_motion(head, input)
            {
                if let Some(trace) = &self.inject.trace {
                    trace.remote(peer, &packet);
                }
                pending.time = time;
                let source = pending.source.unwrap_or(peer);
                let previous = pending.arrival.take();
                if self.layout.devices.contains(&source) {
                    pending.arrival = time.map(|time| (source, time, at, false));
                }
                if let Some((source, time, at, lossy)) = previous {
                    self.record_jitter(peer, source, time, at, lossy);
                }
                self.remote_activity(source, at);
                return true;
            }
        }
        // Stop at the first edge (including control, malformed or retired frames).
        // Normal dispatch processes it after this batch, under the same stream.
        pair.lookahead = Some((bytes, at));
        false
    }
    pub(super) fn cursor_diagnostics(&mut self) {
        self.cursor
            .diagnostics
            .emit(self.micros(), self.inject.trace.as_deref());
    }
    pub(super) fn cursor_invalidate(&mut self) {
        self.cursor.context = None;
    }
    pub(super) fn cursor_scope(&mut self) {
        let router = self.adapter.router();
        let game = router.game_mode();
        let context = (
            game.epoch,
            game.holder,
            game.active,
            router.paused(),
            self.emergency_sequence,
            self.source_modes_revision,
            Arc::as_ptr(&self.layout) as usize,
            self.input_safety,
        );
        if self.cursor.context.as_ref() != Some(&context) {
            self.cursor.context = Some(context);
            self.cursor.scope = self.cursor.scope.wrapping_add(1);
            self.inject.pointer_scope(self.cursor.scope);
        }
    }
    pub(super) fn cursor_inbound(&mut self, peer: DeviceId, message: Message, source: Option<DeviceId>) {
        self.cursor_scope();
        // SourceStart discards motion, including its virtual displacement. If
        // Router advances first, a later read timeout can replay the lost delta.
        if pointer_motion(&message, true) && self.inject.discard_source_motion() {
            return;
        }
        let router = self.adapter.router();
        let game_escape = router.game_escape_readback(source.unwrap_or(peer));
        if pointer_motion(&message, game_escape)
            && self.adapter.attached(peer)
            && router.has_pointer_focus()
            && !router.paused()
            && (!router.game_mode().active || game_escape)
            && !router.local_displays().is_empty()
        {
            // Later motion from this stream may join this read. The first ordering
            // boundary stays in lookahead until the entire displacement is routed.
            debug_assert!(self.cursor.pending.is_none());
            if game_escape {
                self.adapter
                    .router_mut()
                    .reconcile_game_escape_snapshot(source.unwrap_or(peer), None, None);
            }
            self.cursor.pending = Some(Pending {
                game_escape,
                peer,
                source,
                message,
                scope: self.cursor.scope,
                revision: self.cursor.revision,
                read: self.inject.read_cursor(self.cursor.scope),
                retry: None,
                at: self.now,
                time: self.input_time,
                report: self.input_report,
                arrival: None,
            });
            return;
        }
        if clip_decision(&message) {
            self.refresh_system_cursor_clip();
        }
        self.adapter.inbound(peer, message);
    }
    pub(super) fn cursor_resume(&mut self) {
        self.cursor_scope();
        if let Some(late) = self.cursor.late.take() {
            match late.try_recv() {
                Ok(sample) => self.cursor.diagnostics.late(sample.read_us),
                Err(TryRecvError::Empty) => self.cursor.late = Some(late),
                Err(TryRecvError::Disconnected) => {}
            }
            // A late sample predates the timeout's submitted delta. It informs
            // the next read cycle, but its coordinates cannot be adopted without
            // a new FIFO barrier AFTER that delta's native acceptance.
        }
        let Some(mut pending) = self.cursor.pending.take() else {
            return;
        };
        if pending.scope != self.cursor.scope
            || !self.adapter.attached(pending.peer)
            || self.stopping
            || self.paused
            || self.update_hold.is_some()
        {
            return; // A focus/session/safety boundary never replays old input.
        }
        // The press may have begun while this packet waited for its FIFO read.
        // Apply the same discard policy before either reconciliation or timeout.
        if self.inject.discard_source_motion() {
            return;
        }
        if pending.game_escape
            && !self
                .adapter
                .router()
                .game_escape_readback(pending.source.unwrap_or(pending.peer))
        {
            // A local release can race the pending read. Route relative motion
            // normally, without adopting the sample or scheduling another read.
            self.input_time = pending.time;
            self.input_report = pending.report;
            self.adapter.inbound(pending.peer, pending.message);
            self.outputs(pending.source);
            if let Some((source, time, arrived, lossy)) = pending.arrival {
                self.record_jitter(pending.peer, source, time, arrived, lossy);
            }
            self.input_time = None;
            self.input_report = None;
            return;
        }
        // One prediction may bypass a slow read. Until that read retires, another
        // timeout would enqueue another read/move pair behind the same blocked
        // native call. Keep folding this batch and use the worker's completion wake.
        if self.cursor.late.is_none() && self.now.saturating_duration_since(pending.at) >= MAX_WAIT {
            self.cursor.diagnostics.timeout(
                self.now.saturating_duration_since(pending.at).as_micros() as u64,
                self.micros(),
                self.inject.trace.as_deref(),
            );
            self.cursor.late = Some(pending.read);
            // No sample, rebase, clip refresh, fault or retroactive replay. Route
            // from today's predicted state and let later input follow in FIFO.
            self.input_time = pending.time;
            self.input_report = pending.report;
            self.adapter.inbound(pending.peer, pending.message);
            self.outputs(pending.source);
            if let Some((source, time, arrived, lossy)) = pending.arrival {
                self.record_jitter(pending.peer, source, time, arrived, lossy);
            }
            self.input_time = None;
            self.input_report = None;
            return;
        }
        if let Some(retry) = pending.retry {
            if self.now < retry {
                self.cursor.pending = Some(pending);
                return;
            }
            pending.read = self.inject.read_cursor(pending.scope);
            pending.retry = None;
        }
        let sample = match pending.read.try_recv() {
            Ok(sample) => Some(sample),
            Err(TryRecvError::Empty) => {
                self.cursor.pending = Some(pending);
                return;
            }
            Err(TryRecvError::Disconnected) => None,
        };
        if pending.revision != self.cursor.revision {
            // Local capture advanced while the worker read was in flight. Keep
            // the raw delta, but never apply that older sample to the new base.
            pending.revision = self.cursor.revision;
            pending.read = self.inject.read_cursor(pending.scope);
            self.cursor.pending = Some(pending);
            return;
        }
        let now = self.micros();
        let decision = sample.map_or(Decision::Unavailable, |s| {
            self.cursor.reconcile.observe(pending.scope, s.observation, now)
        });
        self.cursor.diagnostics.observe(
            decision,
            sample.map_or(0, |s| s.read_us),
            self.now.saturating_duration_since(pending.at).as_micros() as u64,
            now,
            self.inject.trace.as_deref(),
        );
        match decision {
            Decision::WaitUntil(at) => {
                pending.retry = Some(self.start + Duration::from_micros(at));
                self.cursor.pending = Some(pending);
                return;
            }
            Decision::Stale => {
                pending.read = self.inject.read_cursor(pending.scope);
                self.cursor.pending = Some(pending);
                return;
            }
            _ => {}
        }
        let position = match decision {
            Decision::Rebase(p) | Decision::Ambiguous(p) => Some(p),
            _ => None,
        };
        let clip = sample.and_then(|s| s.clip);
        self.clip_poll_at = self.now + Duration::from_millis(100);
        self.clip_available = clip.is_some();
        if pending.game_escape {
            // Relative injection has no predicted absolute endpoint. Even an
            // unchanged/Expected read is fresh boundary evidence for this packet.
            self.adapter.router_mut().reconcile_game_escape_snapshot(
                pending.source.unwrap_or(pending.peer),
                sample.and_then(|s| s.observation.position),
                clip,
            );
        } else {
            self.adapter.router_mut().reconcile_target_snapshot(position, clip);
        }
        // Consume exactly once, after resolving the base and constraint. Router
        // remains the sole authority for gain, gap, resistance, drag and crossing.
        self.input_time = pending.time;
        self.input_report = pending.report;
        self.adapter.inbound(pending.peer, pending.message);
        self.outputs(pending.source);
        if let Some((source, time, arrived, lossy)) = pending.arrival {
            self.record_jitter(pending.peer, source, time, arrived, lossy);
        }
        self.input_time = None;
        self.input_report = None;
    }
}
