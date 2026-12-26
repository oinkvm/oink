//! Re-pair two singletons split by independent offline removals. The old
//! connection exchanges revocations only. The new connection proposes a
//! private source group; only a locally initiated, verified PAKE can install it.
use super::*;
use oink_network::pair_journal::Decision;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Checking(LinkId),
    Yielding(LinkId),
    Releasing(LinkId),
    Dialing,
    Proposed(LinkId),
}

pub(super) struct Repair {
    pair: PairId,
    peer: Boot,
    phase: Phase,
    original: [u8; 32],
    target: [u8; 32],
    source: Option<State>,
}

impl Owner {
    pub(super) fn repairing(&self, pair: PairId) -> bool {
        self.repair.as_ref().is_some_and(|r| r.pair == pair)
    }

    pub(super) fn removal_window(&self, link: &Link) -> bool {
        let roster = self.state.roster();
        let peer = link.peer_boot.device_id;
        link.path == LinkPath::Direct
            && link.peer.as_ref().and_then(|p| p.anchor().ok()) == Some(roster.anchor())
            && !roster.contains(peer)
            && roster.next_epoch(peer).is_ok_and(|n| n > 1)
    }

    fn can_repair(&self, peer: DeviceId) -> bool {
        self.author_group_registers
            && !self.sleeping
            && !self.needs_apply
            && self.pending_revocation.is_none()
            && !self.sessions.values().any(|s| s.departing)
            && !self.stored.has_join_visibility()
            && self.blocks.as_ref().is_some_and(|b| !b.contains(peer))
            && self
                .state
                .roster()
                .removed_only_peer(self.identity.id(), peer)
                .unwrap_or(false)
            && self.journal.pending_projection().is_ok_and(|p| p.is_none())
            && self.journal.recoveries().is_ok_and(|entries| {
                entries
                    .iter()
                    .all(|entry| !matches!(entry.outcome, Decision::Pending | Decision::Unconfirmed))
            })
    }

    /// Only called from an explicit start, never discovery, lookup or redial.
    pub(super) fn check_removal(&mut self, pair: PairId, id: LinkId, peer: Boot, greeting: &admission::Peer) {
        if self.repairing(pair) {
            return;
        }
        if self.repair.is_some() || self.pairs.has_lease(peer) {
            self.fail_connecting_pair(pair, dto::PairCode::QueueFull);
            return;
        }
        if self.blocks.as_ref().is_none_or(|b| b.contains(peer.device_id)) {
            self.fail_connecting_pair(pair, dto::PairCode::PermissionDenied);
            return;
        }
        if !self.can_repair(peer.device_id) {
            self.fail_connecting_pair(pair, dto::PairCode::MergeConflict);
            return;
        }
        let result = (|| -> v1::Result<()> {
            let request = admission::request_roster(&self.state, self.identity.id(), greeting.hash()?, 0)?;
            self.repair = Some(Repair {
                pair,
                peer,
                phase: Phase::Checking(id),
                original: self.state.digest()?,
                target: greeting
                    .greeting
                    .roster_digest()?
                    .ok_or(v1::ErrorCode::AuthenticationFailed)?
                    .0,
                source: None,
            });
            // A stale member consumes our revocation during request admission.
            // Do not populate the ordinary sent/accepted admission slots.
            self.send(id, request)
        })();
        if result.is_err() {
            self.fail_connecting_pair(pair, dto::PairCode::MembershipRevoked);
        }
    }

    // Crossed requests share one selected connection. Its outbound side
    // continues, while the inbound side has already queued its reply.
    pub(super) fn yield_simultaneous_repair(&mut self, id: LinkId) {
        if let Some(r) = &mut self.repair
            && r.phase == Phase::Checking(id)
            && self.sessions[&id].direction == Direction::Inbound
            && self.sessions[&id]
                .peer
                .as_ref()
                .is_some_and(|p| p.greeting.advert().and_then(|a| a.count()) == Ok(1))
        {
            // Drain the crossed Reply without treating it as a member reply
            // (which would close C0 before our own reply has drained).
            r.phase = Phase::Yielding(id);
        }
    }

    pub(super) fn handle_repair_reply(&mut self, id: LinkId, reply: &dto::Reply) -> v1::Result<bool> {
        if self.repair.as_ref().is_some_and(|r| r.phase == Phase::Yielding(id)) {
            return Ok(true);
        }
        let Some(r) = self.repair.as_ref().filter(|r| r.phase == Phase::Checking(id)) else {
            return Ok(false);
        };
        let peer = r.peer;
        let pair = r.pair;
        let link = &self.sessions[&id];
        if self.peer_link(peer) != Some(id)
            || link.path != LinkPath::Direct
            || r.original != self.state.digest()?
            || !admission::mutual_removal(
                self.state.roster(),
                self.identity.id(),
                peer.device_id,
                link.peer.as_ref().ok_or(v1::ErrorCode::NotReady)?,
                reply,
            )?
        {
            self.fail_connecting_pair(pair, dto::PairCode::MergeConflict);
            return Ok(true);
        }
        let fresh = State::create(
            &self.identity,
            &self.local.value().name()?.0,
            &self.local.value().os()?.0,
            now_ms(),
        )?;
        // Carry the local manual placement and visibility, never foreign screens.
        let original = v1::layout::register_value(&self.state.layout()?)?;
        let mut own = Vec::new();
        for device in original.devices()?.0 {
            if wire::read_device(&device.device()?)? == self.identity.id() {
                own.push(device.write());
            }
        }
        let mut layout = original.into_raw();
        layout.insert(1, RawValue::Array(own));
        let mut stored = self.stored.clone();
        stored.state = fresh.wire().clone();
        stored
            .edit_layout(&fresh.layout()?.version()?, |raw| {
                *raw = layout;
                Ok(())
            })
            .map_err(|_| v1::ErrorCode::StateConflict)?;
        let repair = self.repair.as_mut().expect("checked");
        repair.source = Some(State::verify(stored.state, fresh.roster().anchor())?);
        repair.phase = Phase::Releasing(id);
        self.close(id, Disconnect::LeavingGroup);
        Ok(true)
    }

    /// N0 publishes the released selection before Lost. This is a single new
    /// handshake with a different source and the original UI deadline.
    pub(super) fn dial_repair_after_release(&mut self, id: LinkId) -> bool {
        let Some(r) = self.repair.as_mut().filter(|r| r.phase == Phase::Releasing(id)) else {
            return false;
        };
        let pair = r.pair;
        r.phase = Phase::Dialing;
        let start = &self.connecting[&pair];
        if self.sleeping
            || Instant::now() >= start.deadline
            || self
                .links
                .dial(
                    start.device,
                    vec![start.address],
                    DialMode::DirectOnly,
                    DialOrigin::Initial,
                )
                .is_err()
        {
            self.fail_connecting_pair(pair, dto::PairCode::PreparedPeerLost);
        }
        true
    }

    pub(super) fn bind_repair_link(&mut self, id: LinkId, peer: Boot, path: LinkPath, outbound: bool) {
        if let Some(r) = &mut self.repair
            && r.peer.device_id == peer.device_id
            && r.phase == Phase::Dialing
        {
            if outbound && path == LinkPath::Direct && peer == r.peer {
                r.phase = Phase::Proposed(id);
            } else {
                let pair = r.pair;
                self.fail_connecting_pair(pair, dto::PairCode::IdentityChanged);
            }
        }
    }

    pub(super) fn repair_link(&self, id: LinkId) -> bool {
        self.repair.as_ref().is_some_and(|r| match r.phase {
            Phase::Checking(link) | Phase::Yielding(link) | Phase::Proposed(link) => link == id,
            Phase::Releasing(_) | Phase::Dialing => false,
        })
    }

    pub(super) fn proposed_link(&self, id: LinkId) -> bool {
        self.repair.as_ref().is_some_and(|r| r.phase == Phase::Proposed(id))
    }

    pub(super) fn repair_source(&self, id: LinkId) -> Option<&State> {
        self.repair
            .as_ref()
            .filter(|r| r.phase == Phase::Proposed(id))?
            .source
            .as_ref()
    }

    pub(super) fn repair_message_allowed(&self, id: LinkId, message: &Message) -> bool {
        matches!(
            message,
            Message::ConfigPairQueued(_)
                | Message::ConfigPairAccept(_)
                | Message::ConfigPairDeclined(_)
                | Message::ConfigPairFeedback(_)
                | Message::ConfigPairPake(_)
                | Message::ConfigPairCancel(_)
                | Message::ConfigPairEnded(_)
        ) && self
            .transactions
            .associated_pair(id.0, message)
            .is_some_and(|pair| self.repairing(pair))
    }

    pub(super) fn repair_anchor(&self, pair: PairId, link: LinkId, greeting: &admission::Peer) -> v1::Result<Anchor> {
        let Some(r) = self.repair.as_ref().filter(|r| r.pair == pair) else {
            if self.proposed_link(link) {
                return Err(v1::ErrorCode::StateConflict.into());
            }
            return Ok(self.state.roster().anchor());
        };
        if self.peer_link(r.peer) != Some(link)
            || self.sessions[&link].path != LinkPath::Direct
            || self.state.digest()? != r.original
            || greeting.anchor()? != self.state.roster().anchor()
            || greeting.greeting.advert()?.count()? != 1
            || greeting.greeting.roster_digest()?.map(|h| h.0) != Some(r.target)
        {
            return Err(v1::ErrorCode::StateConflict.into());
        }
        Ok(self
            .repair_source(link)
            .ok_or(v1::ErrorCode::StateConflict)?
            .roster()
            .anchor())
    }

    pub(super) fn install_verified_source(&mut self, view: &pairing::View) -> Result<Option<[u8; 32]>, dto::PairCode> {
        if !self.repairing(view.id) {
            return Ok(None);
        }
        let changed = dto::PairCode::StateChanged;
        let link = self.peer_link(view.peer).ok_or(changed)?;
        let greeting = self.sessions[&link].peer.as_ref().ok_or(changed)?;
        let source = self.repair_anchor(view.id, link, greeting).map_err(|_| changed)?;
        if view.direction != pairing::Direction::Outgoing
            || !self.can_repair(view.peer.device_id)
            || view.context.source_group().map_err(|_| changed)?.0 != source.group.0
            || view.context.source_root_id().map_err(|_| changed)?.0 != source.root
        {
            return Err(changed);
        }
        let r = self.repair.as_mut().expect("checked");
        let target = r.target;
        let fresh = r.source.take().ok_or(changed)?;
        self.commit(fresh).map_err(|_| dto::PairCode::LocalStorageFailed)?;
        self.repair = None;
        Ok(Some(target))
    }

    pub(super) fn discard_repair(&mut self, pair: PairId) {
        if self.repairing(pair) {
            let r = self.repair.take().expect("checked");
            if let Phase::Proposed(id) = r.phase {
                self.close(id, Disconnect::LeavingGroup);
            }
        }
    }

    pub(super) fn repair_link_lost(&mut self, id: LinkId) {
        let Some(r) = &self.repair else { return };
        let pair = r.pair;
        if r.phase == Phase::Checking(id) {
            self.fail_connecting_pair(pair, dto::PairCode::MembershipRevoked);
        } else if r.phase == Phase::Yielding(id) {
            self.fail_connecting_pair(pair, dto::PairCode::SupersededByPairing);
        } else if r.phase == Phase::Proposed(id) {
            if self.connecting.contains_key(&pair) {
                self.fail_connecting_pair(pair, dto::PairCode::PreparedPeerLost);
            } else {
                let effects = self.pairs.lost(r.peer);
                self.pair_effects(effects);
            }
        }
    }
}
