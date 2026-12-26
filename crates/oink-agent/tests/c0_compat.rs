//! Frozen execution boundary from public 0.3.3 build 100 (3c0f57552) and
//! in-house 101 (f403d7dbc). The files were byte-identical at those revisions.
use oink_protocol::v1::{
    self, ErrorCode, RawMap, RawValue, Result, dto, labels, limits, retained, schema,
    schema::{WireDto, WireValue},
};
#[path = "fixtures/compat/layout_0_3_7.rs"]
mod layout_0_3_7;
#[path = "fixtures/compat/layout_100_101.rs"]
mod legacy_layout;
#[allow(dead_code)]
#[path = "fixtures/compat/retained_100_101.rs"]
mod legacy_retained;
use oink_agent::config_module::{group_store::StoredGroupState, layout_wire};
use oink_display::layout::{CrossingResistance, Layout, ScreenId, ScreenPlacement, SizeSource};
use oink_foundation::Rect;
use oink_network::{admission, group_state::State, identity::Identity};

#[test]
fn c0_100_101_admit_current_layout_with_visibility_and_preserve_it_on_edit() {
    let a = Identity::from_seed([1; 32]);
    let b = Identity::from_seed([2; 32]);
    let fresh = State::create(&a, "new", "test", 1).unwrap();
    let base = fresh
        .with_roster(&fresh.roster().add(&a, b.id(), "old", "test", 2).unwrap())
        .unwrap();
    for hidden in [false, true] {
        let mut layout = Layout::default();
        layout.screens.push(ScreenPlacement {
            id: ScreenId::new(a.id(), "screen"),
            name: "screen".into(),
            local: Rect::new(0., 0., 1., 1.),
            rect: Rect::new(0., 0., 1., 1.),
            size_source: SizeSource::Reported,
            primary: true,
            builtin: false,
            device_hidden: hidden,
            screen_hidden: hidden,
            device_visibility_known: true,
            screen_visibility_known: true,
        });
        let value = layout_wire::to_wire(&layout, dto::LayoutSource::Manual).unwrap();
        let mut stored = StoredGroupState::new(a.id(), base.wire().clone()).unwrap();
        stored
            .edit_layout(&base.layout().unwrap().version().unwrap(), |raw| {
                *raw = value.into_raw();
                Ok(())
            })
            .unwrap();
        let unchanged = stored.layout_register().unwrap();
        assert!(!stored.edit_layout(&unchanged.version().unwrap(), |_| Ok(())).unwrap());
        assert_eq!(stored.layout_register().unwrap(), unchanged);
        let projected = v1::layout::register_value(&unchanged).unwrap();
        assert_eq!(
            projected,
            layout_wire::to_wire(&layout_wire::from_wire(&projected).unwrap(), dto::LayoutSource::Manual).unwrap()
        );
        let new = State::verify(stored.state, base.roster().anchor()).unwrap();
        let v1::Message::ConfigRequest(request) = admission::request(&new, a.id(), [7; 32], 0).unwrap() else {
            panic!()
        };
        let bytes = v1::frame::encode(&v1::Message::ConfigRequest(request), v1::limits::CONFIG_FRAME).unwrap();
        let v1::Message::ConfigRequest(request) = v1::frame::OpaqueFrame::parse_exact(&bytes, v1::limits::CONFIG_FRAME)
            .unwrap()
            .decode()
            .unwrap()
        else {
            panic!()
        };
        let old = admission::receive_request(&base, &request, b.id(), a.id(), [7; 32]).unwrap();
        let reg = old.layout().unwrap();
        legacy_retained::verify_register(&reg).unwrap();
        legacy_layout::require_supported_geometry(&dto::LayoutValue::from_raw(reg.value().unwrap()).unwrap())
            .expect("100/101 must execute the admitted geometry");
        let v1::Message::ConfigReply(reply) = admission::reply(&old, b.id(), [7; 32], 0).unwrap() else {
            panic!()
        };
        let accepted = admission::receive_reply(&new, &new, &reply, a.id(), b.id(), [7; 32]).unwrap();
        let v1::Message::ConfigDone(done) = admission::done(&accepted.acknowledged, [7; 32]).unwrap() else {
            panic!()
        };
        admission::receive_done(&old, &done, [7; 32]).unwrap();
        // The old editor preserves unknown register-envelope fields, hashes them,
        // and increments the same version. The new reader must recover visibility.
        let edited = legacy_retained::edit_register(
            &reg,
            &reg.version().unwrap(),
            oink_network::wire_identity::device(b.id()),
            |raw| {
                raw.insert(2, dto::LayoutSource::Default.write());
                Ok(())
            },
        )
        .unwrap();
        let mut state_raw = old.wire().raw().clone();
        let v1::RawValue::Array(registers) = state_raw.get_mut(&2).unwrap() else {
            panic!()
        };
        *registers
            .iter_mut()
            .find(|v| dto::Register::read(v).unwrap().kind().unwrap() == 2)
            .unwrap() = edited.write();
        let mut restored = StoredGroupState::new(a.id(), dto::GroupState::from_raw(state_raw).unwrap()).unwrap();
        // Exercise a native refresh through the same edit entry point.
        restored.edit_layout(&edited.version().unwrap(), |_| Ok(())).unwrap();
        let projected = layout_wire::from_register(&restored.layout_register().unwrap()).unwrap();
        assert_eq!(projected.screens[0].device_hidden, hidden);
    }
}

#[test]
fn released_editors_keep_a_corner_block_and_crossing_resistance_they_do_not_know() {
    let owner = Identity::from_seed([1; 32]);
    let device = oink_network::wire_identity::device(owner.id());
    let fresh = State::create(&owner, "new", "test", 1).unwrap();
    let mut layout = Layout::default();
    layout.screens.push(ScreenPlacement {
        id: ScreenId::new(owner.id(), "screen"),
        name: "screen".into(),
        local: Rect::new(0., 0., 1., 1.),
        rect: Rect::new(0., 0., 1., 1.),
        size_source: SizeSource::Reported,
        primary: true,
        builtin: false,
        device_hidden: false,
        screen_hidden: false,
        device_visibility_known: false,
        screen_visibility_known: false,
    });
    let write = |register: &dto::Register, layout: &Layout| {
        let value = layout_wire::to_wire(layout, dto::LayoutSource::Manual).unwrap();
        v1::layout::edit_register(register, &register.version().unwrap(), device.clone(), |raw| {
            *raw = value.into_raw();
            Ok(())
        })
        .unwrap()
    };
    let plain = write(&fresh.layout().unwrap(), &layout);
    assert!(
        plain.layout_visibility().unwrap().is_none(),
        "zero and off add no metadata"
    );

    layout.set_corner_block(owner.id(), 35);
    layout.settings.crossing_resistance = CrossingResistance::High;
    let current = write(&plain, &layout);
    let geometry = dto::LayoutValue::from_raw(current.value().unwrap()).unwrap();
    legacy_layout::require_supported_geometry(&geometry).unwrap();
    layout_0_3_7::require_supported_geometry(&geometry).unwrap();
    legacy_retained::verify_register(&current).unwrap();
    // 0.3.7 projects the layout without the values it does not know.
    let old = layout_0_3_7::register_value(&current).unwrap();
    assert!(!old.raw().contains_key(&5));
    assert!(!old.devices().unwrap().0[0].raw().contains_key(&6));

    // A 0.3.7 peer hides the screen and moves the device: key 7 is rewritten.
    let edited = layout_0_3_7::edit_register(&current, &current.version().unwrap(), device.clone(), |raw| {
        let Some(RawValue::Array(groups)) = raw.get_mut(&1) else {
            panic!("devices")
        };
        let RawValue::Map(group) = &mut groups[0] else {
            panic!("device")
        };
        group.insert(3, 2.0_f64.write());
        group.insert(5, true.write());
        Ok(())
    })
    .unwrap();
    retained::verify_register(&edited).unwrap();
    let merged = retained::merge_register(&current, &edited).unwrap();
    let received = layout_wire::from_register(&merged).unwrap();
    assert_eq!(received.corner_block(owner.id()), 35);
    assert_eq!(received.settings.crossing_resistance, CrossingResistance::High);
    assert!(received.screens[0].device_hidden);
    assert_eq!(received.screens[0].rect.w, 2.0);

    let mut cleared = received;
    cleared.set_corner_block(owner.id(), 0);
    cleared.settings.crossing_resistance = CrossingResistance::Off;
    let cleared = write(&merged, &cleared);
    let metadata = cleared.layout_visibility().unwrap().unwrap();
    assert!(!metadata.contains_key(&5) && !metadata.contains_key(&6));
    let cleared = layout_wire::from_register(&cleared).unwrap();
    assert_eq!(cleared.corner_block(owner.id()), 0);
    assert_eq!(cleared.settings.crossing_resistance, CrossingResistance::Off);

    // A level this release cannot read is off and leaves the rest of the layout alone.
    for unreadable in [9_u32.write(), RawValue::from("high"), RawValue::Map(Default::default())] {
        let mut raw = merged.raw().clone();
        let Some(RawValue::Map(metadata)) = raw.get_mut(&7) else {
            panic!("metadata")
        };
        metadata.insert(6, unreadable);
        raw.insert(6, retained::register_digest(&raw).unwrap().write());
        let register = dto::Register::from_raw(raw).unwrap();
        let mut read = layout_wire::from_register(&register).unwrap();
        assert_eq!(read.settings.crossing_resistance, CrossingResistance::Off);
        assert_eq!(read.corner_block(owner.id()), 35);
        assert!(read.screens[0].device_hidden);
        read.settings.crossing_resistance = CrossingResistance::Medium;
        let edited = write(&register, &read);
        assert_eq!(layout_wire::from_register(&edited).unwrap(), read);
    }
}
