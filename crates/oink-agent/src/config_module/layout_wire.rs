//! Shared rigid computer placements. Native screen geometry is owned by its OS;
//! canvas rectangles are expanded views and are never independently persisted.
use oink_display::layout::{
    CrossingResistance, Layout, LayoutSettings, NativeRefresh, ScreenId, ScreenPlacement, SizeSource,
};
use oink_foundation::{DeviceId, Point, Rect};
use oink_protocol::v1::{
    self, ErrorCode, RawMap, RawValue, dto,
    schema::{WireDto, WireValue},
};
pub fn validate(layout: &dto::LayoutValue) -> v1::Result<()> {
    // Layout key 5, device keys 5 and 6 and screen key 11 are in-process projections of
    // register key 7. Strip them before applying the frozen executable-geometry validator; it is never
    // retained in the baseline value sent to an old peer.
    let mut raw = layout.raw().clone();
    raw.remove(&5);
    if let Some(RawValue::Array(groups)) = raw.get_mut(&1) {
        for group in groups {
            if let RawValue::Map(group) = group {
                group.remove(&5);
                group.remove(&6);
                if let Some(RawValue::Array(screens)) = group.get_mut(&4) {
                    for screen in screens {
                        if let RawValue::Map(screen) = screen {
                            screen.remove(&11);
                        }
                    }
                }
            }
        }
    }
    let clean = dto::LayoutValue::from_raw(raw)?;
    v1::layout::require_supported_geometry(&clean)
}
fn native_device(device: &dto::DeviceId) -> v1::Result<DeviceId> {
    Ok(DeviceId(
        device
            .public_key()?
            .0
            .try_into()
            .map_err(|_| ErrorCode::UnsupportedValue)?,
    ))
}
/// A level from a later release reads as off.
pub(crate) fn crossing_resistance(number: u32) -> CrossingResistance {
    match number {
        1 => CrossingResistance::Medium,
        2 => CrossingResistance::High,
        _ => CrossingResistance::Off,
    }
}
/// The wire number; `None` for off, which is not written.
pub(crate) fn crossing_resistance_number(level: CrossingResistance) -> Option<u32> {
    match level {
        CrossingResistance::Off => None,
        CrossingResistance::Medium => Some(1),
        CrossingResistance::High => Some(2),
    }
}
pub fn from_wire(value: &dto::LayoutValue) -> v1::Result<Layout> {
    validate(value)?;
    let mut screens = Vec::new();
    let mut corner_blocks = Vec::new();
    for group in value.devices()?.0 {
        corner_blocks.push((native_device(&group.device()?)?, group.corner_block()?));
        let k = group.scale()?;
        let origin = group.origin()?;
        for screen in group.screens()?.0 {
            let id = screen.id()?;
            let r = screen.local()?;
            let local = Rect::new(r.x()?, r.y()?, r.w()?, r.h()?);
            screens.push(ScreenPlacement {
                id: ScreenId::new(native_device(&id.device()?)?, id.display()?.0),
                name: screen.name()?.0,
                local,
                rect: Rect::new(
                    origin.x()? + local.x * k,
                    origin.y()? + local.y * k,
                    local.w * k,
                    local.h * k,
                ),
                size_source: match screen.size_source()? {
                    dto::SizeSource::Reported => SizeSource::Reported,
                    dto::SizeSource::Estimated => SizeSource::Estimated,
                    dto::SizeSource::Manual => SizeSource::Manual,
                    _ => return Err(ErrorCode::UnsupportedValue.into()),
                },
                primary: screen.primary()?,
                builtin: screen.builtin()?,
                device_hidden: group.hidden()?,
                screen_hidden: screen.hidden()?,
                device_visibility_known: group.raw().contains_key(&5),
                screen_visibility_known: screen.raw().contains_key(&11),
            });
        }
    }
    let st = value.topology()?;
    let mut layout = Layout {
        screens,
        corner_blocks: Vec::new(),
        settings: LayoutSettings {
            gap_travel: st.gap_travel()?,
            overlap_tolerance: st.overlap_tolerance()?,
            minimum_portal: st.minimum_portal()?,
            portal_snap: st.portal_snap()?,
            walls: st.walls()?,
            endpoint_reach: st.endpoint_reach()?,
            crossing_resistance: crossing_resistance(value.crossing_resistance()?),
        },
    };
    for (device, percent) in corner_blocks {
        layout.set_corner_block(device, u8::try_from(percent).unwrap_or(u8::MAX));
    }
    Ok(layout)
}
pub fn from_register(register: &dto::Register) -> v1::Result<Layout> {
    from_wire(&v1::layout::register_value(register)?)
}
pub fn has_device_visibility_record(register: &dto::Register, device: DeviceId) -> v1::Result<bool> {
    let Some(metadata) = register.layout_visibility()? else {
        return Ok(false);
    };
    for key in [1, 3] {
        let Some(value) = metadata.get(&key) else {
            continue;
        };
        let list = oink_protocol::v1::schema::List::<dto::DeviceId, 256>::read(value)?;
        if list.0.iter().any(|candidate| native_device(candidate) == Ok(device)) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn rect(r: Rect) -> RawValue {
    RawValue::Map([(1, r.x.write()), (2, r.y.write()), (3, r.w.write()), (4, r.h.write())].into())
}
fn point(p: Point) -> RawValue {
    RawValue::Map([(1, p.x.write()), (2, p.y.write())].into())
}
fn to_screen(s: &ScreenPlacement) -> v1::Result<dto::ScreenPlacement> {
    let mut fields = [
        (
            1,
            RawValue::Map(
                [
                    (1, crate::config::store::wire_device(s.id.device).write()),
                    (2, RawValue::from(s.id.display.as_str())),
                ]
                .into(),
            ),
        ),
        (2, RawValue::from(s.name.as_str())),
        (3, rect(s.local)),
        (
            5,
            match s.size_source {
                SizeSource::Reported => dto::SizeSource::Reported,
                SizeSource::Estimated => dto::SizeSource::Estimated,
                SizeSource::Manual => dto::SizeSource::Manual,
            }
            .write(),
        ),
        (9, s.primary.write()),
        (10, s.builtin.write()),
    ]
    .into_iter()
    .collect::<RawMap>();
    if s.screen_visibility_known {
        fields.insert(11, s.screen_hidden.write());
    }
    dto::ScreenPlacement::from_raw(fields)
}
pub fn to_wire(layout: &Layout, source: dto::LayoutSource) -> v1::Result<dto::LayoutValue> {
    let mut groups = Vec::new();
    for device in layout
        .screens
        .iter()
        .map(|s| s.id.device)
        .collect::<std::collections::BTreeSet<_>>()
    {
        let (origin, k) = layout.device_transform(device).ok_or(ErrorCode::StateConflict)?;
        let mut screens = Vec::new();
        for s in layout.screens.iter().filter(|s| s.id.device == device) {
            let expected = Rect::new(
                origin.x + s.local.x * k,
                origin.y + s.local.y * k,
                s.local.w * k,
                s.local.h * k,
            );
            if [
                s.rect.x - expected.x,
                s.rect.y - expected.y,
                s.rect.w - expected.w,
                s.rect.h - expected.h,
            ]
            .into_iter()
            .any(|d| d.abs() > 1e-9)
            {
                return Err(ErrorCode::StateConflict.into());
            }
            screens.push(to_screen(s)?.write());
        }
        let mut fields: RawMap = [
            (1, crate::config::store::wire_device(device).write()),
            (2, point(origin)),
            (3, k.write()),
            (4, RawValue::Array(screens)),
        ]
        .into();
        if layout
            .screens
            .iter()
            .any(|s| s.id.device == device && s.device_visibility_known)
        {
            fields.insert(
                5,
                layout
                    .screens
                    .iter()
                    .any(|s| s.id.device == device && s.device_hidden)
                    .write(),
            );
        }
        let percent = layout.corner_block(device);
        if percent > 0 {
            fields.insert(6, u32::from(percent).write());
        }
        groups.push(RawValue::Map(fields));
    }
    let s = &layout.settings;
    let mut fields: RawMap = [
        (1, RawValue::Array(groups)),
        (2, source.write()),
        (
            4,
            RawValue::Map(
                [
                    (6, s.gap_travel.write()),
                    (7, s.overlap_tolerance.write()),
                    (8, s.minimum_portal.write()),
                    (9, s.portal_snap.write()),
                    (10, s.walls.write()),
                    (12, s.endpoint_reach.write()),
                ]
                .into(),
            ),
        ),
    ]
    .into();
    if let Some(level) = crossing_resistance_number(s.crossing_resistance) {
        fields.insert(5, level.write());
    }
    let value = dto::LayoutValue::from_raw(fields)?;
    validate(&value)?;
    Ok(value)
}
/// Read the owner-only layout inputs from a complete accepted preference
/// baseline. Missing or unsupported inputs cannot silently enable a device.
pub fn owner_preferences(
    preferences: &[dto::DevicePreference],
) -> v1::Result<oink_display::layout::OwnerLayoutPreferences> {
    use oink_display::layout::{OwnerLayoutPreferences, ScreenPreference, SpeedMode};
    fn value(preferences: &[dto::DevicePreference], option: dto::LocalOption) -> v1::Result<RawValue> {
        let mut items = preferences.iter().filter(|item| item.option() == Ok(option));
        let value = items.next().ok_or(ErrorCode::StateConflict)?.value()?;
        if items.next().is_some() {
            return Err(ErrorCode::StateConflict.into());
        }
        Ok(value)
    }
    let screen_shared = bool::read(&value(preferences, dto::LocalOption::ScreenShared)?)?;
    let screen_preferences =
        dto::ScreenPreferencesValue::read(&value(preferences, dto::LocalOption::ScreenPreferences)?)?;
    let speed_mode = match dto::SpeedMode::read(&value(preferences, dto::LocalOption::SpeedMode)?)? {
        dto::SpeedMode::Physical => SpeedMode::Physical,
        dto::SpeedMode::ScreenProportional => SpeedMode::ScreenProportional,
        _ => return Err(ErrorCode::UnsupportedValue.into()),
    };
    let mut screens = std::collections::BTreeMap::new();
    for screen in screen_preferences.screens()?.0 {
        if screens
            .insert(
                screen.display()?.0,
                ScreenPreference {
                    remote_gain: screen.remote_gain()?,
                    gain: screen.gain()?,
                    enabled: screen.enabled()?,
                },
            )
            .is_some()
        {
            return Err(ErrorCode::StateConflict.into());
        }
    }
    Ok(OwnerLayoutPreferences {
        screen_shared,
        device_gain: screen_preferences.device_gain()?,
        speed_mode,
        screens,
    })
}

/// Seed one device's legacy owner visibility into the shared layout. The
/// caller invokes this only when that device has no key7 record; later starts
/// and later peers never rewrite an existing global value.
pub fn seed_owner_visibility(
    raw: &mut RawMap,
    device: DeviceId,
    owner: &oink_display::layout::OwnerLayoutPreferences,
) -> v1::Result<()> {
    let value = dto::LayoutValue::from_raw(raw.clone())?;
    let mut groups = value.devices()?.0;
    for group in &mut groups {
        if native_device(&group.device()?)? != device {
            continue;
        }
        let mut fields = group.raw().clone();
        fields.entry(5).or_insert_with(|| (!owner.screen_shared).write());
        let screens = group
            .screens()?
            .0
            .into_iter()
            .map(|screen| {
                let mut fields = screen.raw().clone();
                let enabled = owner
                    .screens
                    .get(&screen.id()?.display()?.0)
                    .is_none_or(|preference| preference.enabled);
                fields.entry(11).or_insert_with(|| (!enabled).write());
                Ok(RawValue::Map(fields))
            })
            .collect::<v1::Result<Vec<_>>>()?;
        fields.insert(4, RawValue::Array(screens));
        *group = dto::DevicePlacement::from_raw(fields)?;
    }
    let mut root = value.into_raw();
    root.insert(1, RawValue::Array(groups.iter().map(WireValue::write).collect()));
    *raw = root;
    Ok(())
}
pub(crate) fn same_screen(a: &dto::ScreenId, b: &dto::ScreenId) -> v1::Result<bool> {
    Ok(a.device()?.ordering_key()? == b.device()?.ordering_key()? && a.display()? == b.display()?)
}

/// Check the same stored values used by observe_frame, without rounding a
/// transform reconstructed from a scaled or temporarily empty desktop.
#[cfg(windows)]
pub(super) fn frame_matches_placement(
    value: &dto::LayoutValue,
    frame: &super::detached::NativeFrame,
) -> v1::Result<bool> {
    for group in value.devices()?.0 {
        if native_device(&group.device()?)? == frame.device {
            let origin = group.origin()?;
            return Ok(Point::new(origin.x()?, origin.y()?) == frame.expected_origin && group.scale()? == frame.scale);
        }
    }
    Ok(false)
}

#[derive(Clone, Debug)]
pub struct DisplaySync {
    pub layout: dto::LayoutValue,
    pub detached: super::detached::DetachedScreens,
    pub changed: bool,
}
/// Refresh only this owner's native geometry. Keep the group transform even with
/// no connected screens; reattachment uses current OS bounds, never stale canvas
/// rectangles. Detached records retain identity extensions and last native geometry.
pub fn sync_local_displays(
    current: &dto::LayoutValue,
    device: DeviceId,
    members: &[DeviceId],
    displays: &[oink_display::DisplayInfo],
    detached: &super::detached::DetachedScreens,
    now_ms: u64,
) -> v1::Result<DisplaySync> {
    validate(current)?;
    let mut groups = current.devices()?.0;
    let index = groups
        .iter()
        .position(|g| g.device().and_then(|d| native_device(&d)) == Ok(device));
    let mut memory = detached.clone();
    let old_screens = index
        .map(|i| groups[i].screens())
        .transpose()?
        .map(|s| s.0)
        .unwrap_or_default();
    for screen in &old_screens {
        if !displays
            .iter()
            .any(|d| screen.id().and_then(|id| id.display()).is_ok_and(|key| key.0 == d.key))
        {
            memory
                .remember(screen.clone(), now_ms)
                .map_err(|_| ErrorCode::UnsupportedValue)?;
        }
    }
    let mut expanded = from_wire(current)?;
    // Retained nonmembers are replicated verbatim, never executable geometry or
    // obstacles. Native observation must not normalize their stale placements.
    expanded.screens.retain(|s| members.contains(&s.id.device));
    let before = expanded.clone();
    let mut history = NativeRefresh::default();
    if let Some(i) = index {
        let stored = groups[i].origin()?;
        let origin = Point::new(stored.x()?, stored.y()?);
        let scale = groups[i].scale()?;
        history.placement = Some((origin, scale));
        history.device_hidden = groups[i].hidden()?;
        for saved in &memory.screens {
            let id = saved.placement.id()?;
            if native_device(&id.device()?)? == device {
                history.returning.insert(id.display()?.0, saved.placement.hidden()?);
                if old_screens.is_empty() && saved.placement.size_source()? == dto::SizeSource::Manual {
                    history.manual = true;
                }
            }
        }
        history.restored_origin = memory.observe_frame(device, origin, scale, &before, displays);
    } else {
        memory.frame = None;
    }
    let origin = expanded.sync_device_with_history(device, displays, &history);
    if let Some(frame) = &mut memory.frame {
        frame.expected_origin = origin;
    }
    // Carry colliding peers' translations into the register, retaining every
    // untouched field and exact stored origin (including nonmember extensions).
    for group in &mut groups {
        let peer = native_device(&group.device()?)?;
        if peer == device {
            continue;
        }
        if let Some(old) = before.screens.iter().find(|s| s.id.device == peer)
            && let Some(next) = expanded.screen(&old.id)
        {
            let dx = next.rect.x - old.rect.x;
            let dy = next.rect.y - old.rect.y;
            if dx != 0.0 || dy != 0.0 {
                let origin = group.origin()?;
                let mut raw = group.raw().clone();
                raw.insert(2, point(Point::new(origin.x()? + dx, origin.y()? + dy)));
                *group = dto::DevicePlacement::from_raw(raw)?;
            }
        }
    }
    let generated = to_wire(&expanded, current.source()?)?;
    let mut group = match generated
        .devices()?
        .0
        .into_iter()
        .find(|g| g.device().and_then(|d| native_device(&d)) == Ok(device))
    {
        Some(group) => group,
        None if index.is_some() => groups[index.expect("existing group")].clone(),
        None => {
            return Ok(DisplaySync {
                layout: current.clone(),
                detached: memory,
                changed: false,
            });
        }
    };
    let mut raw = group.raw().clone();
    if let Some(i) = index {
        // Never re-infer the persisted transform from expanded rectangles.
        raw.insert(2, point(origin));
        raw.insert(3, groups[i].scale()?.write());
        if groups[i].raw().contains_key(&5) {
            raw.insert(5, groups[i].hidden()?.write());
        } else {
            raw.remove(&5);
        }
    }
    let mut records = Vec::new();
    for screen in group.screens()?.0.into_iter().filter(|_| !displays.is_empty()) {
        let id = screen.id()?;
        let saved = old_screens
            .iter()
            .find(|s| s.id().is_ok_and(|other| same_screen(&id, &other) == Ok(true)))
            .or_else(|| memory.find(&id));
        let mut retained = saved.map(|s| s.raw().clone()).unwrap_or_default();
        for (key, value) in screen.raw() {
            if *key != 1 || !retained.contains_key(key) {
                retained.insert(*key, value.clone());
            }
        }
        records.push(RawValue::Map(retained));
    }
    raw.insert(4, RawValue::Array(records));
    group = dto::DevicePlacement::from_raw(raw)?;
    if let Some(i) = index {
        groups[i] = group;
    } else {
        groups.push(group);
    }
    let mut raw = current.raw().clone();
    raw.insert(1, RawValue::Array(groups.iter().map(WireValue::write).collect()));
    // Native observations are automatic even when the retained layout was
    // originally authored by a manual edit. An unchanged refresh stays exact.
    if raw != *current.raw() {
        raw.insert(2, dto::LayoutSource::Default.write());
    }
    let layout = dto::LayoutValue::from_raw(raw)?;
    validate(&layout)?;
    Ok(DisplaySync {
        changed: layout != *current,
        layout,
        detached: memory,
    })
}
fn fields(current: &mut RawMap, before: &RawMap, after: &RawMap, known: &[u32]) {
    for key in known {
        if before.get(key) != after.get(key) {
            match after.get(key) {
                Some(v) => {
                    current.insert(*key, v.clone());
                }
                None => {
                    current.remove(key);
                }
            }
        }
    }
}
/// Patch known geometry and preserve stable identity extensions. Empty groups
/// survive edits so unplugging the last display never forgets device placement.
pub fn patch(current: &mut RawMap, before: &dto::LayoutValue, after: &dto::LayoutValue) -> v1::Result<()> {
    validate(before)?;
    validate(after)?;
    let latest = dto::LayoutValue::from_raw(current.clone())?;
    validate(&latest)?;
    let old = before.devices()?.0;
    let edited = after.devices()?.0;
    let mut groups = Vec::new();
    for group in latest.devices()?.0 {
        let key = group.device()?.ordering_key()?;
        let prior = old
            .iter()
            .find(|g| g.device().and_then(|d| d.ordering_key()) == Ok(key.clone()));
        let next = edited
            .iter()
            .find(|g| g.device().and_then(|d| d.ordering_key()) == Ok(key.clone()));
        if let Some(next) = next {
            let mut raw = group.raw().clone();
            if let Some(prior) = prior {
                fields(&mut raw, prior.raw(), next.raw(), &[2, 3, 5, 6]);
            }
            let old_screens = group.screens()?.0;
            let screens = next
                .screens()?
                .0
                .into_iter()
                .map(|screen| {
                    let id = screen.id()?;
                    let mut raw = old_screens
                        .iter()
                        .find(|s| s.id().is_ok_and(|other| same_screen(&id, &other) == Ok(true)))
                        .map(|s| s.raw().clone())
                        .unwrap_or_default();
                    for (key, value) in screen.raw() {
                        if *key != 1 || !raw.contains_key(key) {
                            raw.insert(*key, value.clone());
                        }
                    }
                    Ok(RawValue::Map(raw))
                })
                .collect::<v1::Result<Vec<_>>>()?;
            raw.insert(4, RawValue::Array(screens));
            groups.push(RawValue::Map(raw));
        } else if prior.is_none() {
            groups.push(group.write());
        }
    }
    for group in edited {
        if !latest
            .devices()?
            .0
            .iter()
            .any(|g| g.device().and_then(|d| d.ordering_key()) == group.device().and_then(|d| d.ordering_key()))
        {
            groups.push(group.write());
        }
    }
    let mut raw = current.clone();
    raw.insert(1, RawValue::Array(groups));
    fields(&mut raw, before.raw(), after.raw(), &[2, 4, 5]);
    validate(&dto::LayoutValue::from_raw(raw.clone())?)?;
    *current = raw;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotplug_preserves_owner_and_noncolliders_in_recorded_three_computer_layout() {
        // Diagnostic layout revisions 117 -> 118, 2026-10-23. Identities and
        // display names are synthetic; all native and canvas coordinates are exact.
        let retired_laptop = DeviceId([11; 32]);
        let above = DeviceId([22; 32]);
        let retired_large = DeviceId([33; 32]);
        let changed = DeviceId([44; 32]);
        let unrelated = DeviceId([55; 32]);
        let mut builtin = display("builtin", 0.0, 0.0);
        builtin.bounds = Rect::new(0.0, 0.0, 1728.0, 1117.0);
        builtin.pixel_width = 3456;
        builtin.pixel_height = 2234;
        builtin.is_primary = true;
        builtin.is_builtin = true;
        let mut external = display("external", 1496.0, -1080.0);
        external.bounds = Rect::new(1496.0, -1080.0, 1920.0, 1080.0);
        external.pixel_width = 1920;
        external.pixel_height = 1080;
        let mut large = display("large", 0.0, 0.0);
        large.bounds = Rect::new(0.0, 0.0, 3840.0, 2160.0);
        large.pixel_width = 3840;
        large.pixel_height = 2160;
        large.is_primary = true;
        let mut layout = Layout::auto(&[
            (changed, vec![builtin.clone()]),
            (above, vec![large.clone()]),
            (unrelated, vec![builtin.clone()]),
            (retired_large, vec![large]),
            (retired_laptop, vec![builtin.clone()]),
        ]);
        let scale = 0.5018144325252422 / 1728.0;
        layout.place_device(
            changed,
            Point::new(0.19628255740738265, -1.1102230246251565e-16),
            scale,
            true,
        );
        layout.place_device(
            above,
            Point::new(0.654165322276049, -0.4195967062023351),
            0.7459496999152622 / 3840.0,
            true,
        );
        layout.place_device(
            unrelated,
            Point::new(0.8192865465286432, 0.02796160827244118),
            scale,
            true,
        );
        // The register also retained two old, no-longer-member computers. They
        // must never become obstacles or cause cascading movement of live ones.
        layout.place_device(
            retired_large,
            Point::new(0.6060010288883654, -0.4591005033232923),
            0.8161786725747416 / 3840.0,
            true,
        );
        layout.place_device(
            retired_laptop,
            Point::new(0.8047854579208121, 0.024531430265244347),
            scale,
            true,
        );
        let wire = to_wire(&layout, dto::LayoutSource::Manual).unwrap();
        let update = sync_local_displays(
            &wire,
            changed,
            &[changed, above, unrelated],
            &[builtin.clone(), external.clone()],
            &Default::default(),
            1,
        )
        .unwrap();
        let repaired = from_wire(&update.layout).unwrap();
        for device in [unrelated, retired_large, retired_laptop] {
            assert_eq!(
                repaired.device_transform(device),
                layout.device_transform(device),
                "a native hotplug must not relocate another computer"
            );
            let before = wire
                .devices()
                .unwrap()
                .0
                .into_iter()
                .find(|g| native_device(&g.device().unwrap()) == Ok(device))
                .unwrap();
            let after = update
                .layout
                .devices()
                .unwrap()
                .0
                .into_iter()
                .find(|g| native_device(&g.device().unwrap()) == Ok(device))
                .unwrap();
            assert_eq!(
                after, before,
                "other owners' retained register records must be byte-for-byte unchanged"
            );
        }
        let mut active = repaired.clone();
        active
            .screens
            .retain(|s| [changed, above, unrelated].contains(&s.id.device));
        assert!(active.overlaps().is_empty());
        let own = repaired.screen(&ScreenId::new(changed, "builtin")).unwrap();
        let new = repaired.screen(&ScreenId::new(changed, "external")).unwrap();
        assert!((new.rect.x - own.rect.x - 1496.0 * scale).abs() < 1e-12);
        assert!((new.rect.y - own.rect.y + 1080.0 * scale).abs() < 1e-12);
        assert_eq!(
            own.rect,
            layout.screen(&ScreenId::new(changed, "builtin")).unwrap().rect
        );
        assert_eq!(repaired.device_transform(changed), layout.device_transform(changed));
        assert_ne!(repaired.device_transform(above), layout.device_transform(above));
        let repeat = sync_local_displays(
            &update.layout,
            changed,
            &[changed, above, unrelated],
            &[builtin, external],
            &update.detached,
            2,
        )
        .unwrap();
        assert_eq!(from_wire(&repeat.layout).unwrap().screens, repaired.screens);
    }

    fn display(key: &str, x: f64, y: f64) -> oink_display::DisplayInfo {
        oink_display::DisplayInfo {
            key: key.into(),
            name: key.into(),
            bounds: Rect::new(x, y, 1000.0, 600.0),
            pixel_width: 2000,
            pixel_height: 1200,
            reference_extent: Some(oink_foundation::Size::new(1.0, 0.6)),
            rotation_deg: 0,
            is_primary: key == "a",
            is_builtin: false,
            is_virtual: false,
        }
    }
    fn fixture() -> (DeviceId, dto::LayoutValue) {
        let device = DeviceId([11; 32]);
        let mut layout = Layout::auto(&[(device, vec![display("a", 0.0, 0.0), display("b", -1000.0, 100.0)])]);
        let (origin, scale) = layout.device_transform(device).unwrap();
        layout.place_device(device, origin, scale, true);
        (device, to_wire(&layout, dto::LayoutSource::Manual).unwrap())
    }
    #[test]
    fn device_exclusion_roundtrips_and_survives_empty_group_and_new_screen() {
        let (device, wire) = fixture();
        let mut layout = from_wire(&wire).unwrap();
        for s in &mut layout.screens {
            s.device_hidden = true;
            s.device_visibility_known = true;
        }
        let hidden = to_wire(&layout, dto::LayoutSource::Manual).unwrap();
        assert!(hidden.devices().unwrap().0[0].hidden().unwrap());
        let removed = sync_local_displays(&hidden, device, &[device], &[], &Default::default(), 1).unwrap();
        assert!(removed.layout.devices().unwrap().0[0].hidden().unwrap());
        let restored = sync_local_displays(
            &removed.layout,
            device,
            &[device],
            &[display("a", 0., 0.), display("new", 1000., 0.)],
            &removed.detached,
            2,
        )
        .unwrap();
        let observed = from_wire(&restored.layout).unwrap();
        assert_eq!(observed.screens.len(), 2);
        assert!(observed.screens.iter().all(|s| s.device_hidden));
        assert!(
            to_wire(&observed, dto::LayoutSource::Manual)
                .unwrap()
                .devices()
                .unwrap()
                .0[0]
                .hidden()
                .unwrap()
        );
    }
    #[test]
    fn native_refresh_preserves_exact_stored_origin_when_first_screen_has_negative_bounds() {
        let (device, wire) = fixture();
        let mut groups = wire.devices().unwrap().0;
        let mut group = groups[0].raw().clone();
        let mut screens = groups[0].screens().unwrap().0;
        screens.reverse();
        group.insert(4, RawValue::Array(screens.iter().map(WireValue::write).collect()));
        group.insert(2, point(Point::new(0.1, 0.2)));
        groups[0] = dto::DevicePlacement::from_raw(group).unwrap();
        let mut raw = wire.raw().clone();
        raw.insert(1, RawValue::Array(groups.iter().map(WireValue::write).collect()));
        let wire = dto::LayoutValue::from_raw(raw).unwrap();
        let refreshed = sync_local_displays(
            &wire,
            device,
            &[device],
            &[display("b", -1000.0, 100.0), display("a", 0.0, 0.0)],
            &Default::default(),
            1,
        )
        .unwrap();
        assert_eq!(
            refreshed.layout, wire,
            "expanded rectangle roundoff must not move the persisted native anchor"
        );
        let changed = sync_local_displays(
            &wire,
            device,
            &[device],
            &[display("b", -1000.0, -400.0), display("a", 0.0, 0.0)],
            &Default::default(),
            2,
        )
        .unwrap();
        assert_eq!(changed.layout.source().unwrap(), dto::LayoutSource::Default);
        assert_eq!(
            changed.layout.devices().unwrap().0[0].origin().unwrap(),
            wire.devices().unwrap().0[0].origin().unwrap()
        );
    }

    #[test]
    fn register_contains_one_transform_and_no_per_screen_canvas_rectangles() {
        let (_, value) = fixture();
        let group = &value.devices().unwrap().0[0];
        assert_eq!(group.screens().unwrap().0.len(), 2);
        assert!(group.screens().unwrap().0.iter().all(|s| !s.raw().contains_key(&4)));
        let expanded = from_wire(&value).unwrap();
        assert_eq!(to_wire(&expanded, dto::LayoutSource::Manual).unwrap(), value);
        let mut invalid = expanded;
        invalid.screens[1].rect.x += 1.0;
        assert_eq!(
            to_wire(&invalid, dto::LayoutSource::Manual).unwrap_err().code,
            ErrorCode::StateConflict
        );
    }
    #[test]
    fn unplug_all_and_reattach_preserves_group_origin_scale_and_identity_extensions() {
        let (device, value) = fixture();
        let mut raw = value.raw().clone();
        let RawValue::Array(groups) = raw.get_mut(&1).unwrap() else {
            panic!()
        };
        let RawValue::Map(group) = &mut groups[0] else { panic!() };
        let RawValue::Array(screens) = group.get_mut(&4).unwrap() else {
            panic!()
        };
        let RawValue::Map(screen) = &mut screens[1] else {
            panic!()
        };
        let RawValue::Map(id) = screen.get_mut(&1).unwrap() else {
            panic!()
        };
        id.insert(99, RawValue::from("retained"));
        let value = dto::LayoutValue::from_raw(raw).unwrap();
        let original = value.devices().unwrap().0[0].clone();
        let removed = sync_local_displays(&value, device, &[device], &[], &Default::default(), 1).unwrap();
        assert_eq!(removed.detached.screens.len(), 2);
        assert!(removed.layout.devices().unwrap().0[0].screens().unwrap().0.is_empty());
        let reattached = sync_local_displays(
            &removed.layout,
            device,
            &[device],
            &[display("b", 200.0, -600.0)],
            &removed.detached,
            2,
        )
        .unwrap();
        let group = reattached.layout.devices().unwrap().0[0].clone();
        assert_eq!(group.origin().unwrap(), original.origin().unwrap());
        assert_eq!(group.scale().unwrap(), original.scale().unwrap());
        let screen = group.screens().unwrap().0[0].clone();
        assert_eq!(screen.id().unwrap().raw().get(&99), Some(&RawValue::from("retained")));
        assert_eq!(screen.size_source().unwrap(), dto::SizeSource::Manual);
        assert_eq!(screen.local().unwrap().x().unwrap(), 200.0);
        assert_eq!(screen.local().unwrap().y().unwrap(), -600.0);
    }
    #[test]
    fn reattaching_to_an_empty_group_still_repairs_newly_occupied_geometry() {
        let a = DeviceId([11; 32]);
        let b = DeviceId([12; 32]);
        let info = display("a", 0.0, 0.0);
        let mut layout = Layout::auto(&[(a, vec![info.clone()]), (b, vec![info.clone()])]);
        layout.place_device(a, Point::default(), 1.0, true);
        layout.place_device(b, Point::new(1000.0, 0.0), 1.0, true);
        let wire = to_wire(&layout, dto::LayoutSource::Manual).unwrap();
        let removed = sync_local_displays(&wire, a, &[a, b], &[], &Default::default(), 1).unwrap();
        let mut raw = removed.layout.raw().clone();
        let mut groups = removed.layout.devices().unwrap().0;
        let index = groups
            .iter()
            .position(|g| native_device(&g.device().unwrap()).unwrap() == b)
            .unwrap();
        let mut occupied = groups[index].raw().clone();
        occupied.insert(2, point(Point::default()));
        groups[index] = dto::DevicePlacement::from_raw(occupied).unwrap();
        raw.insert(1, RawValue::Array(groups.iter().map(WireValue::write).collect()));
        let occupied = dto::LayoutValue::from_raw(raw).unwrap();
        let restored = sync_local_displays(&occupied, a, &[a, b], &[info], &removed.detached, 2).unwrap();
        let expanded = from_wire(&restored.layout).unwrap();
        assert_eq!(expanded.device_transform(b).unwrap().0, Point::default());
        assert_eq!(expanded.device_transform(a).unwrap().0, Point::new(0.0, -600.0));
        assert!(expanded.overlaps().is_empty());
    }
    #[test]
    fn hidden_fallback_loses_its_vertical_offset_on_wake_without_moving_the_primary() {
        use super::super::detached;
        let owner = DeviceId([1; 32]);
        let peer = DeviceId([2; 32]);
        let members = [owner, peer];
        let mut main = display("a", 0., 0.);
        main.bounds = Rect::new(0., 0., 3840., 2160.);
        main.pixel_width = 3840;
        main.pixel_height = 2160;
        let mut second = main.clone();
        second.key = "b".into();
        second.is_primary = false;
        second.bounds.x = 3840.;
        second.bounds.y = -836.;
        let mut fallback = second.clone();
        fallback.is_primary = true;
        fallback.bounds.x = 0.;
        fallback.bounds.y = 0.;
        let mut returned = second.clone();
        returned.bounds.y = 0.;
        let scale = 0.00020593956286688836;
        let origin = Point::new(0.43056394745646875, 0.);
        let mut layout = Layout::auto(&[(owner, vec![main.clone(), second.clone()]), (peer, vec![main.clone()])]);
        layout.place_device(owner, origin, scale, true);
        layout.place_device(peer, Point::new(0.014577259475218707, 0.44482945579247885), scale, true);
        let hidden = layout.screens.iter_mut().find(|s| s.id.display == "b").unwrap();
        hidden.screen_visibility_known = true;
        hidden.screen_hidden = true;
        let original = to_wire(&layout, dto::LayoutSource::Manual).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(detached::DETACHED_FILE);
        let mut current = original.clone();
        let mut memory = detached::DetachedScreens::default();
        for round in 0..12 {
            // Disabled targets still occur in the layout catalog. The first
            // observation can skip the instant with no active paths entirely.
            let mut steps = Vec::new();
            if round % 2 != 0 {
                steps.push(vec![]);
            }
            steps.push(vec![fallback.clone()]);
            steps.push(vec![returned.clone(), main.clone()]);
            steps.push(vec![main.clone(), second.clone()]);
            for displays in steps {
                let next = sync_local_displays(&current, owner, &members, &displays, &memory, round).unwrap();
                current = next.layout;
                memory = next.detached;
                let ids = current
                    .screens()
                    .unwrap()
                    .0
                    .into_iter()
                    .map(|s| s.id().unwrap())
                    .collect::<Vec<_>>();
                memory.applied(&ids);
                detached::save(&path, &memory).unwrap();
                memory = detached::load(&path).unwrap();
                let observed = from_wire(&current).unwrap();
                assert_eq!(current.devices().unwrap().0[1], original.devices().unwrap().0[1]);
                if !displays.is_empty() {
                    let secondary = observed.screens.iter().find(|s| s.id.display == "b").unwrap();
                    assert!(secondary.screen_hidden);
                    assert_eq!(secondary.local, displays.iter().find(|d| d.key == "b").unwrap().bounds);
                }
                if displays.len() == 2 {
                    assert_eq!(
                        current.devices().unwrap().0[0].origin().unwrap(),
                        original.devices().unwrap().0[0].origin().unwrap()
                    );
                }
                assert!(
                    !sync_local_displays(&current, owner, &members, &displays, &memory, round)
                        .unwrap()
                        .changed
                );
            }
        }
    }

    #[test]
    fn primary_sleep_wake_replays_issue_195_without_drift_or_peer_motion() {
        use super::super::detached;
        let a = DeviceId([1; 32]);
        let right = DeviceId([2; 32]);
        let below = DeviceId([3; 32]);
        let left = DeviceId([4; 32]);
        let above = DeviceId([5; 32]);
        let members = [a, right, below, left, above];
        let mut main = display("a", 0., 0.);
        main.bounds = Rect::new(0., 0., 1920., 1080.);
        main.pixel_width = 1920;
        main.pixel_height = 1080;
        let mut portrait = display("portrait", -1080., -392.);
        portrait.bounds = Rect::new(-1080., -392., 1080., 1920.);
        portrait.pixel_width = 1080;
        portrait.pixel_height = 1920;
        portrait.rotation_deg = 90;
        let mut laptop = main.clone();
        laptop.bounds = Rect::new(0., 0., 1710., 1112.);
        laptop.pixel_width = 3420;
        laptop.pixel_height = 2224;
        let pair = [main.clone(), portrait.clone()];
        let mut single = portrait;
        single.is_primary = true;
        single.bounds.x = 0.;
        single.bounds.y = 0.;
        let mut layout = Layout::auto(&[
            (a, pair.to_vec()),
            (right, vec![main.clone()]),
            (below, vec![laptop]),
            (left, vec![main.clone()]),
            (above, vec![main.clone()]),
        ]);
        let scale = 0.0004532616618075801;
        let anchor = Point::new(-0.4895225947521865, 0.030723670860389574);
        layout.place_device(right, Point::new(0.38073979591836726, anchor.y), scale, true);
        layout.place_device(
            below,
            Point::new(anchor.x, 0.5202462656125761),
            0.00027143023562147325,
            true,
        );
        layout.place_device(left, Point::new(anchor.x - 3000. * scale, anchor.y), scale, true);
        layout.place_device(above, Point::new(anchor.x, anchor.y - 1080. * scale), scale, true);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(detached::DETACHED_FILE);
        // The second anchor loses bits if reconstructed by the inverse translation.
        for start in [anchor, Point::new(0.1, 0.2)] {
            if start != anchor {
                for peer in layout.screens.iter_mut().filter(|s| s.id.device != a) {
                    peer.translate(start.x - anchor.x, start.y - anchor.y);
                }
            }
            layout.place_device(a, start, scale, true);
            let original = to_wire(&layout, dto::LayoutSource::Manual).unwrap();
            let initial = from_wire(&original).unwrap();
            assert!(initial.overlaps().is_empty());
            let mut current = original.clone();
            let mut memory = detached::DetachedScreens::default();
            for round in 0..32 {
                let asleep = match round % 4 {
                    0 | 3 => std::slice::from_ref(&single),
                    1 => std::slice::from_ref(&main),
                    _ => &[],
                };
                let mut sequence = vec![asleep];
                if round % 4 == 3 {
                    sequence.push(&[]);
                    sequence.push(std::slice::from_ref(&single));
                }
                sequence.push(&pair);
                for displays in sequence {
                    let result = sync_local_displays(&current, a, &members, displays, &memory, round).unwrap();
                    let observed = from_wire(&result.layout).unwrap();
                    assert!(observed.overlaps().is_empty());
                    assert_eq!(observed.screens.len(), 4 + displays.len());
                    for s in &observed.screens {
                        assert_eq!(s.rect, initial.screen(&s.id).unwrap().rect);
                        assert_eq!(s.size_source, SizeSource::Manual);
                    }
                    let groups = result.layout.devices().unwrap().0;
                    let baseline = original.devices().unwrap().0;
                    assert_eq!(&groups[1..], &baseline[1..]);
                    assert_eq!(groups[0].scale().unwrap(), baseline[0].scale().unwrap());
                    if displays.len() == 2 {
                        assert_eq!(groups[0].origin().unwrap(), baseline[0].origin().unwrap());
                        assert_eq!(observed.device_transform(a), initial.device_transform(a));
                    }
                    assert_eq!(result.layout.source().unwrap(), dto::LayoutSource::Default);
                    current = result.layout;
                    memory = result.detached;
                    let ids = current
                        .screens()
                        .unwrap()
                        .0
                        .into_iter()
                        .map(|s| s.id().unwrap())
                        .collect::<Vec<_>>();
                    memory.applied(&ids);
                    if round < 4 {
                        detached::save(&path, &memory).unwrap();
                        memory = detached::load(&path).unwrap();
                    }
                    let repeated = sync_local_displays(&current, a, &members, displays, &memory, round).unwrap();
                    assert!(!repeated.changed);
                }
                assert!(memory.screens.is_empty());
                assert!(memory.frame.is_none());
            }
        }
    }

    #[test]
    fn partial_desktop_rearrangement_cannot_identify_the_windows_actor() {
        use oink_display::arrangement::{NativeConfiguration, NativeDisplay};
        let id = DeviceId([11; 32]);
        let mut screens = [display("a", 0., 0.), display("b", 1000., 0.), display("c", 2000., 0.)];
        let original = Layout::auto(&[(id, screens.to_vec())]);
        let value = to_wire(&original, dto::LayoutSource::Manual).unwrap();
        let partial = sync_local_displays(&value, id, &[id], &screens[..2], &Default::default(), 1).unwrap();
        // Settings and a driver reset can produce identical observations.
        screens[1].bounds.y = 100.;
        let moved = sync_local_displays(&partial.layout, id, &[id], &screens[..2], &partial.detached, 2).unwrap();
        let live = from_wire(&moved.layout).unwrap();
        assert_eq!(live.screens.iter().find(|s| s.id.display == "b").unwrap().local.y, 100.);
        let current = NativeConfiguration {
            displays: screens
                .into_iter()
                .map(|d| NativeDisplay {
                    key: d.key,
                    bounds: d.bounds,
                    primary: d.is_primary,
                    mode: "mode".into(),
                    mirror_of: None,
                })
                .collect(),
        };
        let plan = moved.detached.frame.unwrap().wake_origins(&current).unwrap();
        assert_eq!(plan.iter().find(|o| o.key == "b").unwrap().origin.y, 0.);
    }

    #[test]
    fn temporary_desktop_keeps_the_original_frame_until_a_new_arrangement_or_restart() {
        use super::super::detached;
        let (id, value) = fixture();
        let single = [display("a", 0., 0.)];
        let mut low = [display("a", 0., 0.), display("b", -500., 0.)];
        low[1].bounds = Rect::new(-500., 0., 500., 300.);
        let sleep = sync_local_displays(&value, id, &[id], &single, &Default::default(), 1).unwrap();
        let temp = sync_local_displays(&sleep.layout, id, &[id], &low, &sleep.detached, 2).unwrap();
        assert!(temp.detached.frame.is_some());
        let repeat = sync_local_displays(&temp.layout, id, &[id], &low, &temp.detached, 3).unwrap();
        assert!(repeat.detached.frame.is_some());
        let mut rotated = low.clone();
        rotated[1].rotation_deg = 90;
        rotated[1].bounds = Rect::new(-300., 0., 300., 500.);
        let next = sync_local_displays(&temp.layout, id, &[id], &rotated, &temp.detached, 4).unwrap();
        assert!(next.detached.frame.is_some());
        let empty = sync_local_displays(&next.layout, id, &[id], &[], &next.detached, 5).unwrap();
        let back = sync_local_displays(&empty.layout, id, &[id], &low, &empty.detached, 6).unwrap();
        let original = [display("a", 0., 0.), display("b", -1000., 100.)];
        let done = sync_local_displays(&back.layout, id, &[id], &original, &back.detached, 7).unwrap();
        assert!(done.detached.frame.is_none());
        assert_eq!(
            from_wire(&done.layout).unwrap().device_transform(id),
            from_wire(&value).unwrap().device_transform(id)
        );
        let mut moved = low.clone();
        moved[1].bounds.y = 40.;
        let mut replaced = low.clone();
        replaced[1].key = "other".into();
        for changed in [moved, replaced] {
            let edit = sync_local_displays(&temp.layout, id, &[id], &changed, &temp.detached, 5).unwrap();
            assert!(edit.detached.frame.is_none());
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(detached::DETACHED_FILE);
        detached::save(&path, &sleep.detached).unwrap();
        assert!(detached::load_at_startup(&path).unwrap().frame.is_some());
        detached::save(&path, &temp.detached).unwrap();
        assert!(detached::load_at_startup(&path).unwrap().frame.is_none());
    }

    #[test]
    fn staged_wake_retains_exact_anchor_until_the_original_primary_returns() {
        let (device, wire) = fixture();
        let mut initial = from_wire(&wire).unwrap();
        initial.place_device(device, Point::new(0.1, 0.2), 0.001, true);
        let initial = to_wire(&initial, dto::LayoutSource::Manual).unwrap();
        let mut single = display("b", 0., 0.);
        single.is_primary = true;
        let mut waking = display("a", 1000., -100.);
        waking.is_primary = false;
        let mut current = initial.clone();
        let mut memory = super::super::detached::DetachedScreens::default();
        for screens in [
            vec![single.clone(), waking.clone()],
            vec![single.clone()],
            vec![single, waking],
            vec![display("a", 0., 0.), display("b", -1000., 100.)],
        ] {
            let result = sync_local_displays(&current, device, &[device], &screens, &memory, 1).unwrap();
            current = result.layout;
            memory = result.detached;
        }
        assert_eq!(
            current.devices().unwrap().0[0].origin().unwrap(),
            initial.devices().unwrap().0[0].origin().unwrap()
        );
        assert!(memory.frame.is_none());
    }

    #[test]
    fn waking_screen_respects_manual_drag_and_scale_while_asleep() {
        let (device, value) = fixture();
        let mut single = display("b", 0., 0.);
        single.is_primary = true;
        let sleep = sync_local_displays(&value, device, &[device], &[single], &Default::default(), 1).unwrap();
        let mut moved = from_wire(&sleep.layout).unwrap();
        moved.place_device(device, Point::new(3., 4.), 0.002, true);
        let manual = to_wire(&moved, dto::LayoutSource::Manual).unwrap();
        let restored = sync_local_displays(
            &manual,
            device,
            &[device],
            &[display("a", 0., 0.), display("b", -1000., 100.)],
            &sleep.detached,
            2,
        )
        .unwrap();
        let actual = from_wire(&restored.layout).unwrap();
        assert_eq!(
            actual.screen(&ScreenId::new(device, "b")).unwrap().rect,
            moved.screens[0].rect
        );
        assert_eq!(
            actual.screen(&ScreenId::new(device, "a")).unwrap().rect,
            Rect::new(5., 3.8, 2., 1.2)
        );
    }

    #[test]
    fn wake_repairs_only_the_returning_owner_and_skips_hidden_screens() {
        let a = DeviceId([1; 32]);
        let b = DeviceId([2; 32]);
        let main = display("a", 0., 0.);
        let pair = [main.clone(), display("b", 1000., 0.)];
        for hidden in [false, true] {
            let mut layout = Layout::auto(&[(a, pair.to_vec()), (b, vec![main.clone()])]);
            layout.place_device(a, Point::default(), 0.001, true);
            layout.place_device(b, Point::new(2., 0.), 0.001, true);
            let sibling = layout.screen_mut(&ScreenId::new(a, "b")).unwrap();
            sibling.screen_visibility_known = true;
            sibling.screen_hidden = hidden;
            let original = to_wire(&layout, dto::LayoutSource::Manual).unwrap();
            let sleep = sync_local_displays(&original, a, &[a, b], &pair[..1], &Default::default(), 1).unwrap();
            let mut moved = from_wire(&sleep.layout).unwrap();
            moved.place_device(b, Point::new(1., 0.), 0.001, true);
            let edit = to_wire(&moved, dto::LayoutSource::Manual).unwrap();
            let restored = sync_local_displays(&edit, a, &[a, b], &pair, &sleep.detached, 2).unwrap();
            let actual = from_wire(&restored.layout).unwrap();
            assert!(actual.overlaps().is_empty());
            assert_eq!(actual.device_transform(b), moved.device_transform(b));
            assert_eq!(actual.device_transform(a) == moved.device_transform(a), hidden);
            let sibling = actual.screen(&ScreenId::new(a, "b")).unwrap();
            assert!(sibling.screen_visibility_known);
            assert_eq!(sibling.screen_hidden, hidden);
        }
    }

    #[test]
    fn primary_origin_rebase_preserves_persisted_canvas_anchor() {
        let (device, value) = fixture();
        let before = from_wire(&value).unwrap();
        let mut a = display("a", 1000., -100.);
        let mut b = display("b", 0., 0.);
        a.is_primary = false;
        b.is_primary = true;
        let update = sync_local_displays(
            &value,
            device,
            &[device],
            &[a.clone(), b.clone()],
            &Default::default(),
            1,
        )
        .unwrap();
        let after = from_wire(&update.layout).unwrap();
        for screen in before.screens {
            let actual = after.screen(&screen.id).unwrap();
            assert!((actual.rect.x - screen.rect.x).abs() < 1e-12);
            assert!((actual.rect.y - screen.rect.y).abs() < 1e-12);
        }
        let repeated = sync_local_displays(&update.layout, device, &[device], &[a, b], &update.detached, 2).unwrap();
        assert!(!repeated.changed);
    }

    #[test]
    fn live_native_rearrangement_keeps_native_origin_and_one_scale() {
        let (device, value) = fixture();
        let before = value.devices().unwrap().0[0].clone();
        let update = sync_local_displays(
            &value,
            device,
            &[device],
            &[display("a", 0.0, 0.0), display("b", 1000.0, -200.0)],
            &Default::default(),
            1,
        )
        .unwrap();
        let after = update.layout.devices().unwrap().0[0].clone();
        assert_eq!(before.origin().unwrap(), after.origin().unwrap());
        assert_eq!(before.scale().unwrap(), after.scale().unwrap());
        let layout = from_wire(&update.layout).unwrap();
        let a = &layout.screens[0];
        let b = &layout.screens[1];
        assert!((b.rect.y - a.rect.y + 200.0 * after.scale().unwrap()).abs() < 1e-12);
        let owners = std::collections::BTreeMap::from([(
            device,
            oink_display::layout::OwnerLayoutPreferences {
                screens: std::collections::BTreeMap::from([(
                    "b".into(),
                    oink_display::layout::ScreenPreference {
                        remote_gain: 1.0,
                        enabled: false,
                        gain: 1.0,
                    },
                )]),
                ..Default::default()
            },
        )]);
        let effective = layout.effective(&owners);
        assert_eq!(effective.screens()[1].rect, b.rect);
        assert!(!effective.screens()[1].enabled);
    }
}
