//! Retained shared-state validation and reconciliation after roster admission.
use crate::{
    identity::Identity,
    roster::{Anchor, Roster},
    wire_identity as wire,
};
use oink_foundation::{DeviceId, GroupId};
use oink_protocol::v1::{
    self, RawMap, RawValue, dto, retained,
    schema::{WireDto, WireValue},
};
use std::{cmp::Ordering, collections::BTreeMap};
#[derive(Clone, Debug)]
pub struct State {
    wire: dto::GroupState,
    roster: Roster,
}
impl State {
    pub fn create(identity: &Identity, name: &str, os: &str, now: u64) -> v1::Result<Self> {
        let group = GroupId(rand::random());
        let roster = Roster::create(identity, group, name, os, now)?;
        let layout = dto::LayoutValue::from_raw(
            [
                (1, RawValue::Array(Vec::new())),
                (2, dto::LayoutSource::Default.write()),
                (4, RawValue::Map(RawMap::new())),
            ]
            .into(),
        )?;
        let version =
            dto::ConfigVersion::from_raw([(1, 1u64.write()), (3, wire::device(identity.id()).write())].into())?;
        let mut register: RawMap = [(1, 2u32.write()), (3, version.write()), (4, layout.write())].into();
        register.insert(6, retained::register_digest(&register)?.write());
        Self::verify(
            dto::GroupState::from_raw(
                [
                    (1, RawValue::Bytes(group.0.to_vec())),
                    (2, RawValue::Array(vec![RawValue::Map(register)])),
                    (3, roster.wire().write()),
                ]
                .into(),
            )?,
            roster.anchor(),
        )?
        .reconcile_pointer_slots(identity.id())?
        .reconcile_device_order(identity.id())
    }
    pub fn verify(state: dto::GroupState, anchor: Anchor) -> v1::Result<Self> {
        Self::verify_envelope(&state, anchor)?;
        let roster = Roster::verify(state.roster()?, anchor)?;
        Self::verify_contents(state, roster)
    }
    // Admission authenticates the statement against the incoming roster before
    // processing any registers. Keep that order and bind both to the same wire.
    pub(crate) fn verify_admission(
        state: dto::GroupState,
        anchor: Anchor,
        check: impl FnOnce(&Roster) -> v1::Result<()>,
    ) -> v1::Result<Self> {
        let roster = Roster::verify(state.roster()?, anchor)?;
        check(&roster)?;
        Self::verify_envelope(&state, anchor)?;
        Self::verify_contents(state, roster)
    }
    fn verify_envelope(state: &dto::GroupState, anchor: Anchor) -> v1::Result<()> {
        if state.group()?.0 != anchor.group.0 {
            return Err(v1::ErrorCode::AuthenticationFailed.into());
        }
        state.encode(v1::limits::CONFIG_STATE)?;
        Ok(())
    }
    fn verify_contents(state: dto::GroupState, roster: Roster) -> v1::Result<Self> {
        let mut layout = false;
        for register in state.registers()?.0 {
            retained::verify_register(&register)?;
            if register.kind()? == 2 {
                validate_layout(&dto::LayoutValue::from_raw(register.value()?)?)?;
                layout = true;
            }
        }
        if !layout {
            return Err(v1::ErrorCode::MalformedFrame.into());
        }
        let state = Self { wire: state, roster };
        state.pointer_slots()?;
        state.device_order()?;
        Ok(state)
    }
    pub fn wire(&self) -> &dto::GroupState {
        &self.wire
    }
    pub fn roster(&self) -> &Roster {
        &self.roster
    }
    pub fn digest(&self) -> v1::Result<[u8; 32]> {
        Ok(retained::sha256(&self.wire.encode(v1::limits::CONFIG_STATE)?).0)
    }
    pub fn layout(&self) -> v1::Result<dto::Register> {
        self.wire
            .registers()?
            .0
            .into_iter()
            .find(|r| r.kind() == Ok(2))
            .ok_or(v1::ErrorCode::MalformedFrame.into())
    }
    pub fn register(&self, kind: u32) -> v1::Result<Option<dto::Register>> {
        Ok(self.wire.registers()?.0.into_iter().find(|r| r.kind() == Ok(kind)))
    }
    /// Set the given keys of one optional retained register value, authored by
    /// `writer` on top of its current version. Unknown value keys are kept, and
    /// an unchanged value is a no-op.
    pub(crate) fn put_register(&self, kind: u32, writer: DeviceId, value: RawMap) -> v1::Result<Self> {
        let current = self.register(kind)?;
        let mut patched = current.as_ref().map(|r| r.value()).transpose()?.unwrap_or_default();
        patched.extend(value);
        if current.as_ref().is_some_and(|r| r.value() == Ok(patched.clone())) {
            return Ok(self.clone());
        }
        let register = if let Some(current) = current {
            retained::edit_register(&current, &current.version()?, wire::device(writer), |raw| {
                *raw = patched;
                Ok(())
            })?
        } else {
            let version = dto::ConfigVersion::from_raw([(1, 1u64.write()), (3, wire::device(writer).write())].into())?;
            let mut raw: RawMap = [(1, kind.write()), (3, version.write()), (4, RawValue::Map(patched))].into();
            let digest = retained::register_digest(&raw)?;
            raw.insert(6, digest.write());
            dto::Register::from_raw(raw)?
        };
        let mut registers = self
            .wire
            .registers()?
            .0
            .into_iter()
            .filter(|r| r.kind() != Ok(kind))
            .collect::<Vec<_>>();
        registers.push(register);
        registers.sort_by_key(|r| r.kind().expect("validated kind"));
        let mut raw = self.wire.raw().clone();
        raw.insert(2, RawValue::Array(registers.iter().map(WireValue::write).collect()));
        Self::verify(dto::GroupState::from_raw(raw)?, self.roster.anchor())
    }
    pub fn with_roster(&self, roster: &Roster) -> v1::Result<Self> {
        let mut raw = self.wire.raw().clone();
        raw.insert(3, roster.wire().write());
        Self::verify(dto::GroupState::from_raw(raw)?, self.roster.anchor())
    }
    pub fn merge(&self, incoming: &dto::GroupState, peer: DeviceId, local: DeviceId) -> v1::Result<Self> {
        let other = Self::verify(incoming.clone(), self.roster.anchor())?;
        self.merge_member(&other, peer, local)
    }
    pub(crate) fn merge_member(&self, other: &Self, peer: DeviceId, local: DeviceId) -> v1::Result<Self> {
        let roster = self.roster.merge_verified(&other.roster)?;
        if !roster.contains(peer) || !roster.contains(local) {
            return Err(v1::ErrorCode::AuthenticationFailed.into());
        }
        self.merge_verified(other, roster, Some(local))
    }
    /// An already admitted peer may deliver a signed removal of itself or this
    /// node. Retain that removal before the runtime revokes application authority.
    pub fn receive_update(&self, incoming: &dto::GroupState, peer: DeviceId, local: DeviceId) -> v1::Result<Self> {
        if !self.roster.contains(peer) || !self.roster.contains(local) {
            return Err(v1::ErrorCode::AuthenticationFailed.into());
        }
        let other = Self::verify(incoming.clone(), self.roster.anchor())?;
        self.merge_update(&other, peer, local)
    }
    pub(crate) fn merge_update(&self, other: &Self, peer: DeviceId, local: DeviceId) -> v1::Result<Self> {
        if !self.roster.contains(peer) || !self.roster.contains(local) {
            return Err(v1::ErrorCode::AuthenticationFailed.into());
        }
        let roster = self.roster.merge_verified(&other.roster)?;
        let writer = roster.contains(local).then_some(local);
        self.merge_verified(other, roster, writer)
    }
    fn merge_verified(&self, other: &Self, roster: Roster, writer: Option<DeviceId>) -> v1::Result<Self> {
        let mut registers = self
            .wire
            .registers()?
            .0
            .into_iter()
            .map(|r| Ok((r.kind()?, r)))
            .collect::<v1::Result<BTreeMap<_, _>>>()?;
        for incoming in other.wire.registers()?.0 {
            let kind = incoming.kind()?;
            let merged = if let Some(current) = registers.get(&kind) {
                reconcile_register(current, &incoming, writer)?
            } else {
                incoming
            };
            registers.insert(kind, merged);
        }
        let mut raw = self.wire.raw().clone();
        for (&key, value) in other.wire.raw().range(4..) {
            if let Some(previous) = raw.get(&key)
                && compare_encoded(previous, value)?.is_ge()
            {
                continue;
            }
            raw.insert(key, value.clone());
        }
        raw.insert(2, RawValue::Array(registers.values().map(WireValue::write).collect()));
        raw.insert(3, roster.wire().write());
        // The union was fully verified by Roster::merge_verified and is
        // exactly the value inserted above. All state-level limits still apply.
        let state = dto::GroupState::from_raw(raw)?;
        Self::verify_envelope(&state, self.roster.anchor())?;
        Self::verify_contents(state, roster)
    }

    /// Opaque unversioned group extensions cannot be overwritten at a legacy
    /// receiver. Leave its own copies alone without changing the signed roster.
    pub fn legacy_view(&self, peer_maximums: &BTreeMap<u32, dto::Register>) -> v1::Result<Self> {
        Ok(Self {
            wire: legacy_wire(&self.wire, peer_maximums)?,
            roster: self.roster.clone(),
        })
    }
}

pub fn legacy_wire(
    state: &dto::GroupState,
    peer_maximums: &BTreeMap<u32, dto::Register>,
) -> v1::Result<dto::GroupState> {
    let mut raw: RawMap = state
        .raw()
        .range(..=3)
        .map(|(&key, value)| (key, value.clone()))
        .collect();
    if !peer_maximums.is_empty() {
        let registers = state
            .registers()?
            .0
            .into_iter()
            .map(|register| {
                // There is no greater counter after u64::MAX. The old peer can
                // still admit and use its own saturated fork on this C0.
                if let Some(peer) = peer_maximums.get(&register.kind()?)
                    && retained::version_cmp(&register.version()?, &peer.version()?)?.is_eq()
                {
                    return Ok(peer.write());
                }
                Ok(register.write())
            })
            .collect::<v1::Result<Vec<_>>>()?;
        raw.insert(2, RawValue::Array(registers));
    }
    dto::GroupState::from_raw(raw)
}

fn compare_encoded(a: &RawValue, b: &RawValue) -> v1::Result<Ordering> {
    Ok(a.encode(v1::limits::CONFIG_STATE)?
        .cmp(&b.encode(v1::limits::CONFIG_STATE)?))
}

/// Both registers have already passed complete snapshot verification. A fork
/// in an otherwise valid register is independent of the peer's membership.
fn reconcile_register(
    current: &dto::Register,
    incoming: &dto::Register,
    writer: Option<DeviceId>,
) -> v1::Result<dto::Register> {
    let version = current.version()?;
    if current == incoming || !retained::version_cmp(&version, &incoming.version()?)?.is_eq() {
        return retained::merge_register(current, incoming);
    }
    let digest_order = current.digest()?.0.cmp(&incoming.digest()?.0);
    let order = if digest_order.is_eq() {
        compare_encoded(&current.write(), &incoming.write())?
    } else {
        digest_order
    };
    let winner = if order.is_lt() { incoming } else { current };
    // An authenticated current member can republish the selected value under
    // its own identity. Legacy peers already accept greater counters. Peers
    // repairing in parallel publish the same value and use the existing writer
    // tie-break for their new revisions.
    if let Some(writer) = writer
        && !digest_order.is_eq()
        && version.counter()? < u64::MAX
    {
        return retained::edit_register(winner, &winner.version()?, wire::device(writer), |_| Ok(()));
    }
    Ok(winner.clone())
}
pub fn validate_layout(layout: &dto::LayoutValue) -> v1::Result<()> {
    let mut devices = std::collections::BTreeSet::new();
    for group in layout.devices()?.0 {
        let device = wire::read_device(&group.device()?)?;
        if !devices.insert(device) || group.scale()? <= 0.0 {
            return Err(v1::ErrorCode::StateConflict.into());
        }
        group.origin()?;
        let mut ids = std::collections::BTreeSet::new();
        for screen in group.screens()?.0 {
            let id = screen.id()?;
            if wire::read_device(&id.device()?)? != device || !ids.insert(id.display()?.0) {
                return Err(v1::ErrorCode::StateConflict.into());
            }
            validate_rect(&screen.local()?)?;
        }
    }
    Ok(())
}
pub fn validate_rect(rect: &dto::Rect) -> v1::Result<()> {
    let (x, y, w, h) = (rect.x()?, rect.y()?, rect.w()?, rect.h()?);
    if w <= 0.0 || h <= 0.0 || !(x + w).is_finite() || !(y + h).is_finite() {
        return Err(v1::ErrorCode::UnsupportedValue.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_register_merges_opaquely_without_affecting_layout() {
        fn edit(state: &State, writer: DeviceId, enabled: bool) -> State {
            let mut registers = state.wire().registers().unwrap().0;
            let current = registers.iter().find(|r| r.kind() == Ok(8));
            let register = if let Some(current) = current {
                retained::edit_register(current, &current.version().unwrap(), wire::device(writer), |raw| {
                    raw.insert(1, enabled.write());
                    Ok(())
                })
                .unwrap()
            } else {
                let version =
                    dto::ConfigVersion::from_raw([(1, 1u64.write()), (3, wire::device(writer).write())].into())
                        .unwrap();
                let mut raw: RawMap = [
                    (1, 8u32.write()),
                    (3, version.write()),
                    (
                        4,
                        RawValue::Map([(1, enabled.write()), (90, RawValue::from("retained"))].into()),
                    ),
                ]
                .into();
                raw.insert(6, retained::register_digest(&raw).unwrap().write());
                dto::Register::from_raw(raw).unwrap()
            };
            registers.retain(|r| r.kind() != Ok(8));
            registers.push(register);
            registers.sort_by_key(|register| register.kind().expect("validated register kind"));
            let mut raw = state.wire().raw().clone();
            raw.insert(2, RawValue::Array(registers.iter().map(WireValue::write).collect()));
            State::verify(dto::GroupState::from_raw(raw).unwrap(), state.roster().anchor()).unwrap()
        }
        let a = Identity::from_seed([1; 32]);
        let b = Identity::from_seed([2; 32]);
        let fresh = State::create(&a, "source", "test", 1).unwrap();
        let base = fresh
            .with_roster(&fresh.roster().add(&a, b.id(), "peer", "test", 2).unwrap())
            .unwrap();
        let on = edit(&base, a.id(), true);
        // Opaque encoding/decoding preserves this additive register, as an old peer does.
        let relay = dto::GroupState::from_raw(
            v1::cbor::decode_map(
                &on.wire().encode(v1::limits::CONFIG_STATE).unwrap(),
                v1::limits::CONFIG_STATE,
            )
            .unwrap(),
        )
        .unwrap();
        let adopted = base.merge(&relay, a.id(), b.id()).unwrap();
        let off = edit(&adopted, b.id(), false);
        let merged = on.merge(off.wire(), b.id(), a.id()).unwrap();
        let replay = merged.merge(on.wire(), a.id(), b.id()).unwrap();
        let setting = replay
            .wire()
            .registers()
            .unwrap()
            .0
            .into_iter()
            .find(|r| r.kind() == Ok(8))
            .unwrap();
        assert_eq!(setting.value().unwrap().get(&1), Some(&false.write()));
        assert!(setting.value().unwrap().contains_key(&90));
        assert_eq!(merged.layout().unwrap(), base.layout().unwrap());
        // Concurrent equal-counter edits converge regardless of delivery order.
        let concurrent = edit(&on, a.id(), true);
        assert_eq!(
            off.merge(concurrent.wire(), a.id(), b.id()).unwrap().digest().unwrap(),
            concurrent.merge(off.wire(), b.id(), a.id()).unwrap().digest().unwrap()
        );
        let other = State::create(&b, "other", "test", 3).unwrap();
        assert!(other.merge(on.wire(), a.id(), b.id()).is_err());
    }

    #[test]
    fn admitted_signed_removals_are_retained_before_authority_is_revoked() {
        let a = Identity::from_seed([1; 32]);
        let b = Identity::from_seed([2; 32]);
        let initial = State::create(&a, "source", "test", 1).unwrap();
        let state = initial
            .with_roster(&initial.roster().add(&a, b.id(), "peer", "test", 2).unwrap())
            .unwrap();
        for removed in [a.id(), b.id()] {
            let updated = state
                .with_roster(&state.roster().remove(&b, removed, None, 3).unwrap())
                .unwrap();
            assert!(state.merge(updated.wire(), b.id(), a.id()).is_err());
            let retained = state.receive_update(updated.wire(), b.id(), a.id()).unwrap();
            assert!(!retained.roster().contains(removed));
            assert!(retained.receive_update(state.wire(), b.id(), a.id()).is_err());
        }
    }

    #[test]
    fn stale_layout_update_keeps_local_winner_for_resync() {
        let a = Identity::from_seed([1; 32]);
        let b = Identity::from_seed([2; 32]);
        let fresh = State::create(&a, "source", "test", 1).unwrap();
        let state = fresh
            .with_roster(&fresh.roster().add(&a, b.id(), "peer", "test", 2).unwrap())
            .unwrap();
        let newer = retained::edit_register(
            &state.layout().unwrap(),
            &state.layout().unwrap().version().unwrap(),
            wire::device(a.id()),
            |raw| {
                raw.insert(90, RawValue::from("newer layout"));
                Ok(())
            },
        )
        .unwrap();
        let mut registers = state.wire().registers().unwrap().0;
        let slot = registers.iter_mut().find(|r| r.kind() == Ok(2)).unwrap();
        *slot = dto::Register::read(&newer.write()).unwrap();
        let local = State::verify(
            dto::GroupState::from_raw(
                [
                    (1, state.wire().group().unwrap().write()),
                    (2, RawValue::Array(registers.iter().map(WireValue::write).collect())),
                    (3, state.wire().roster().unwrap().write()),
                ]
                .into(),
            )
            .unwrap(),
            state.roster().anchor(),
        )
        .unwrap();
        let candidate = local.receive_update(state.wire(), b.id(), a.id()).unwrap();
        assert_eq!(candidate.layout().unwrap(), local.layout().unwrap());
        assert_ne!(candidate.layout().unwrap(), state.layout().unwrap());
        // The config actor uses this mismatch to send candidate.wire() back to
        // the source after accepting the stale state.
    }
}
