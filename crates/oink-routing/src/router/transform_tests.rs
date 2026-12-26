use super::*;
use oink_foundation::input::{CapturedEvent, LocalRewrite};
use oink_foundation::input_transform::{InputTransform, KeyMapping, KeyPreset, KeyboardMapping, TargetOverride};

const ME: DeviceId = DeviceId([1; 32]);
const SOURCE: DeviceId = DeviceId([2; 32]);
fn router(os: Os) -> Router {
    let mut r = Router::new(
        RouterConfig::new(
            oink_foundation::session::Boot {
                device_id: ME,
                nonce: [ME.0[0]; 16],
            },
            "local",
            os,
        ),
        Arc::new(crate::SimpleLayout::new()),
    );
    r.fresh_join = false;
    r
}
fn custom(from: KeyCode, to: KeyCode) -> KeyboardMapping {
    KeyboardMapping {
        saved_custom: None,
        preset: KeyPreset::Custom,
        caps_tap_hold: None,
        table: vec![KeyMapping { from, to }],
    }
}
fn keys(r: &mut Router) -> Vec<(KeyCode, bool)> {
    r.drain_outputs()
        .into_iter()
        .filter_map(|o| {
            if let Output::Inject(InjectEvent::Key { code, pressed }) = o {
                Some((code, pressed))
            } else {
                None
            }
        })
        .collect()
}
fn physical(r: &mut Router, code: KeyCode, pressed: bool) -> Disposition {
    // Pure FakeOS input, never posted to an OS or a native diagnostics recorder.
    r.on_local_event(
        &CapturedEvent {
            time_us: 1,
            physical: true,
            source: SourceKind::Keyboard,
            cursor: None,
            event: InputEvent::Key { code, pressed },
        },
        1,
    )
}

#[test]
fn peer_without_an_input_item_uses_source_os_defaults() {
    for target_os in [Os::MacOS, Os::Windows] {
        for source_os in [Os::MacOS, Os::Windows] {
            let mut r = router(target_os);
            r.test_connect(SOURCE, 0);
            r.peers.get_mut(&SOURCE).unwrap().os = source_os;
            // A synced group may contain members without explicit source items.
            r.set_input_transforms(HashMap::new());
            assert!(!r.resolved_transform(SOURCE).reverse_wheel);
            r.target_key(SOURCE, KeyCode::RIGHT_GUI, true);
            r.target_key(SOURCE, KeyCode::RIGHT_GUI, false);
            let output = if source_os == target_os {
                KeyCode::RIGHT_GUI
            } else {
                KeyCode::RIGHT_CTRL
            };
            assert_eq!(keys(&mut r), [(output, true), (output, false)]);
        }
    }
}

#[test]
fn per_source_self_override_and_down_mapping_cover_repeat_release_and_config_edit() {
    let mut r = router(Os::Windows);
    let a = KeyCode::keyboard(4);
    let b = KeyCode::keyboard(5);
    let mut s = InputTransform::initial("macos");
    s.overrides.push(TargetOverride {
        target: ME,
        reverse_wheel: None,
        keyboard: Some(custom(a, b)),
    });
    r.set_input_transforms([(SOURCE, s)].into());
    r.target_key(SOURCE, a, true);
    assert_eq!(keys(&mut r), [(b, true)]);
    r.set_input_transforms([(SOURCE, InputTransform::default())].into());
    r.remote_repeat(SOURCE, 0, a, 1, InputMsg::KeyRepeat { code: a, n: 1 });
    r.target_key(SOURCE, a, false);
    assert_eq!(keys(&mut r), [(b, true), (b, false)]);
}

#[test]
fn focus_targets_choose_once_and_release_their_own_side_specific_mapping() {
    let mut first = router(Os::MacOS);
    let mut cfg = RouterConfig::new(
        oink_foundation::session::Boot {
            device_id: DeviceId([3; 32]),
            nonce: [DeviceId([3; 32]).0[0]; 16],
        },
        "target",
        Os::Windows,
    );
    cfg.os = Os::Windows;
    let mut second = Router::new(cfg, Arc::new(crate::SimpleLayout::new()));
    let mut s = InputTransform::initial("windows");
    s.macos.keyboard = custom(KeyCode::RIGHT_CTRL, KeyCode::RIGHT_ALT);
    s.windows.keyboard = custom(KeyCode::RIGHT_CTRL, KeyCode::RIGHT_GUI);
    first.set_input_transforms([(SOURCE, s.clone())].into());
    second.set_input_transforms([(SOURCE, s)].into());
    // Focus snapshots and forwarding keep the physical identity on both paths.
    first.target_key(SOURCE, KeyCode::RIGHT_CTRL, true);
    second.target_key(SOURCE, KeyCode::RIGHT_CTRL, true);
    first.target_key(SOURCE, KeyCode::RIGHT_CTRL, false);
    second.target_key(SOURCE, KeyCode::RIGHT_CTRL, false);
    assert_eq!(
        keys(&mut first),
        [(KeyCode::RIGHT_ALT, true), (KeyCode::RIGHT_ALT, false)]
    );
    assert_eq!(
        keys(&mut second),
        [(KeyCode::RIGHT_GUI, true), (KeyCode::RIGHT_GUI, false)]
    );
}

#[test]
fn windows_local_sequence_swallow_includes_identity_keys_and_releases_after_focus_moves() {
    let mut r = router(Os::Windows);
    let mut s = InputTransform::initial("windows");
    s.windows.keyboard = custom(KeyCode::LEFT_CTRL, KeyCode::LEFT_ALT);
    r.set_input_transforms([(ME, s)].into());
    let a = KeyCode::keyboard(4);
    for (code, pressed) in [(KeyCode::LEFT_CTRL, true), (a, true), (a, true)] {
        assert_eq!(physical(&mut r, code, pressed), Disposition::Swallow);
    }
    assert_eq!(keys(&mut r), [(KeyCode::LEFT_ALT, true), (a, true), (a, true)]);
    r.holder = SOURCE;
    r.test_connect(SOURCE, 0);
    r.retarget_modifiers();
    r.drain_outputs();
    assert_eq!(physical(&mut r, a, false), Disposition::Swallow);
    assert_eq!(physical(&mut r, KeyCode::LEFT_CTRL, false), Disposition::Swallow);
    assert_eq!(keys(&mut r), [(a, false), (KeyCode::LEFT_ALT, false)]);
    assert!(r.key_refs.is_empty());
}

#[test]
fn mac_local_rewrite_pairs_keys_and_keeps_shortcuts_physical() {
    let mut r = router(Os::MacOS);
    let mut s = InputTransform::initial("macos");
    s.macos.keyboard = custom(KeyCode::LEFT_CTRL, KeyCode::LEFT_GUI);
    r.set_input_transforms([(ME, s)].into());
    assert_eq!(physical(&mut r, KeyCode::LEFT_CTRL, true), Disposition::Pass);
    assert_eq!(
        r.local_rewrite(),
        Some(LocalRewrite::Key {
            code: KeyCode::LEFT_GUI,
            pressed: true
        })
    );
    assert!(r.keys.contains_key(&KeyCode::LEFT_CTRL));
    r.holder = SOURCE;
    r.test_connect(SOURCE, 0);
    r.retarget_modifiers();
    let sent = r.drain_outputs();
    assert!(sent.iter().any(|o| matches!(
        o,
        Output::Send {
            msg: Message::Input(InputMsg::Key {
                code: KeyCode::LEFT_CTRL,
                pressed: true
            }),
            ..
        }
    )));
    assert_eq!(physical(&mut r, KeyCode::LEFT_CTRL, false), Disposition::Pass);
    assert_eq!(
        r.local_rewrite(),
        Some(LocalRewrite::Key {
            code: KeyCode::LEFT_GUI,
            pressed: false
        })
    );
    assert!(r.local_mapped.is_empty());
}

#[test]
fn wheel_both_axes_reverse_but_continuous_input_never_does() {
    for os in [Os::MacOS, Os::Windows] {
        let mut r = router(os);
        let mut s = InputTransform::initial("macos");
        s.macos.reverse_wheel = true;
        s.windows.reverse_wheel = true;
        r.set_input_transforms([(SOURCE, s.clone()), (ME, s)].into());
        for (source, phase, sign) in [
            (SourceKind::Mouse, ScrollPhase::None, -1.),
            (SourceKind::Touchpad, ScrollPhase::None, 1.),
            (SourceKind::Mouse, ScrollPhase::Changed, 1.),
        ] {
            r.inject_scroll(SOURCE, source, 2., 3., ScrollAmount::Lines, phase, None, None);
            assert!(r.drain_outputs().iter().any(|o| matches!(o, Output::Inject(InjectEvent::Scroll { dx, dy, .. }) if dx.signum() == sign && dy.signum() == sign)));
        }
        for source in [SourceKind::Mouse, SourceKind::Touchpad] {
            let event = CapturedEvent {
                time_us: 1,
                physical: true,
                source,
                cursor: None,
                event: InputEvent::Scroll {
                    dx: 2.,
                    dy: 3.,
                    unit: ScrollUnit::Line,
                    phase: ScrollPhase::None,
                    wheel_steps: None,
                    inverted: None,
                },
            };
            let inverted = source == SourceKind::Mouse;
            assert_eq!(
                r.on_local_event(&event, 1),
                if inverted && os == Os::Windows {
                    Disposition::Swallow
                } else {
                    Disposition::Pass
                }
            );
            assert_eq!(
                r.local_rewrite(),
                (inverted && os == Os::MacOS).then_some(LocalRewrite::ReverseWheel)
            );
            let output = r.drain_outputs();
            assert_eq!(
                output.iter().any(
                    |o| matches!(o, Output::Inject(InjectEvent::Scroll { dx, dy, .. }) if *dx == -2. && *dy == -3.)
                ),
                inverted && os == Os::Windows
            );
        }
    }
}

#[test]
fn mac_identity_key_and_custom_key_share_one_native_press() {
    let mut r = router(Os::MacOS);
    let a = KeyCode::keyboard(4);
    let b = KeyCode::keyboard(5);
    let mut s = InputTransform::initial("macos");
    s.macos.keyboard = custom(a, b);
    r.set_input_transforms([(ME, s)].into());
    assert_eq!(physical(&mut r, b, true), Disposition::Pass);
    assert_eq!(physical(&mut r, a, true), Disposition::Swallow);
    assert_eq!(physical(&mut r, b, false), Disposition::Swallow);
    assert_eq!(physical(&mut r, a, false), Disposition::Pass);
    assert_eq!(
        r.local_rewrite(),
        Some(LocalRewrite::Key {
            code: b,
            pressed: false
        })
    );
}

#[test]
fn media_keys_use_the_same_table_and_windows_local_injection_sequence() {
    let a = KeyCode::keyboard(4);
    let play = KeyCode::new(KeyCode::PAGE_CONSUMER, 0xcd);
    let mut r = router(Os::Windows);
    let mut s = InputTransform::initial("windows");
    s.windows.keyboard = custom(play, a);
    r.set_input_transforms([(ME, s)].into());
    assert_eq!(physical(&mut r, play, true), Disposition::Swallow);
    assert_eq!(physical(&mut r, play, false), Disposition::Swallow);
    assert_eq!(keys(&mut r), [(a, true), (a, false)]);
    let mut s = InputTransform::initial("macos");
    s.windows.keyboard = custom(a, play);
    r.set_input_transforms([(SOURCE, s)].into());
    r.target_key(SOURCE, a, true);
    r.target_key(SOURCE, a, false);
    assert_eq!(keys(&mut r), [(play, true), (play, false)]);
}

#[test]
fn return_to_mac_injected_modifier_retains_its_physical_to_logical_flag_mapping() {
    let mut r = router(Os::MacOS);
    let mut s = InputTransform::initial("macos");
    s.macos.keyboard = custom(KeyCode::RIGHT_CTRL, KeyCode::RIGHT_ALT);
    r.set_input_transforms([(ME, s)].into());
    r.target_key(ME, KeyCode::RIGHT_CTRL, true);
    let (mapping, injected) = r.local_modifier_mapping();
    assert!(mapping.contains(&(KeyCode::RIGHT_CTRL, KeyCode::RIGHT_ALT)));
    assert!(injected.contains(&KeyCode::RIGHT_ALT));
    r.target_key(ME, KeyCode::RIGHT_CTRL, false);
    assert_eq!(keys(&mut r), [(KeyCode::RIGHT_ALT, true), (KeyCode::RIGHT_ALT, false)]);
}

#[test]
fn mac_local_unsupported_entries_pass_unchanged_while_other_entries_and_remote_targets_work() {
    let mut r = router(Os::MacOS);
    let a = KeyCode::keyboard(4);
    let b = KeyCode::keyboard(5);
    let play = KeyCode::new(KeyCode::PAGE_CONSUMER, 0xcd);
    let function = KeyCode::new(0xff, 3);
    let mut s = InputTransform::initial("macos");
    s.macos.keyboard = KeyboardMapping {
        saved_custom: None,
        preset: KeyPreset::Custom,
        caps_tap_hold: None,
        table: vec![
            KeyMapping {
                from: KeyCode::CAPS_LOCK,
                to: b,
            },
            KeyMapping { from: play, to: a },
            KeyMapping {
                from: function,
                to: KeyCode::RIGHT_SHIFT,
            },
            KeyMapping { from: a, to: b },
        ],
    };
    r.set_input_transforms([(ME, s.clone()), (SOURCE, s)].into());
    for code in [KeyCode::CAPS_LOCK, play, function] {
        assert_eq!(physical(&mut r, code, true), Disposition::Pass);
        assert_eq!(r.local_rewrite(), None);
        assert_eq!(physical(&mut r, code, false), Disposition::Pass);
        assert_eq!(r.local_rewrite(), None);
    }
    assert_eq!(physical(&mut r, a, true), Disposition::Pass);
    assert_eq!(r.local_rewrite(), Some(LocalRewrite::Key { code: b, pressed: true }));
    physical(&mut r, a, false);
    assert_eq!(
        r.local_rewrite(),
        Some(LocalRewrite::Key {
            code: b,
            pressed: false
        })
    );
    r.drain_outputs();
    for code in [KeyCode::CAPS_LOCK, play, function] {
        r.target_key(SOURCE, code, true);
        r.target_key(SOURCE, code, false);
    }
    assert_eq!(
        keys(&mut r),
        [
            (b, true),
            (b, false),
            (a, true),
            (a, false),
            (KeyCode::RIGHT_SHIFT, true),
            (KeyCode::RIGHT_SHIFT, false)
        ]
    );
}

#[test]
fn mac_entry_with_an_unsupported_local_output_keeps_its_source_physical_key() {
    let mut r = router(Os::MacOS);
    let a = KeyCode::keyboard(4);
    for output in [
        KeyCode::CAPS_LOCK,
        KeyCode::new(KeyCode::PAGE_CONSUMER, 0xe9),
        KeyCode::new(0xff, 3),
    ] {
        let mut s = InputTransform::initial("macos");
        s.macos.keyboard = custom(a, output);
        r.set_input_transforms([(ME, s)].into());
        assert_eq!(physical(&mut r, a, true), Disposition::Pass);
        assert_eq!(r.local_rewrite(), None);
        assert_eq!(physical(&mut r, a, false), Disposition::Pass);
        assert_eq!(r.local_rewrite(), None);
    }
}

#[test]
fn none_drops_down_repeat_up_and_remembers_the_press_mapping() {
    let mut r = router(Os::Windows);
    let a = KeyCode::keyboard(4);
    let mut s = InputTransform::initial("macos");
    s.windows.keyboard = custom(a, KeyCode(0));
    r.set_input_transforms([(SOURCE, s)].into());
    r.target_key(SOURCE, a, true);
    r.set_input_transforms(HashMap::new());
    r.remote_repeat(SOURCE, 0, a, 1, InputMsg::KeyRepeat { code: a, n: 1 });
    r.target_key(SOURCE, a, false);
    assert!(keys(&mut r).is_empty());
    assert!(r.key_refs.is_empty());
}

#[test]
fn fn_maps_to_every_windows_modifier_and_none() {
    for output in (0xe0..=0xe7).map(KeyCode::keyboard).chain([KeyCode(0)]) {
        let mut r = router(Os::Windows);
        let mut s = InputTransform::initial("macos");
        s.windows.keyboard = custom(KeyCode::new(0xff, 3), output);
        assert!(s.validate().is_ok());
        r.set_input_transforms([(SOURCE, s)].into());
        r.target_key(SOURCE, KeyCode::new(0xff, 3), true);
        r.target_key(SOURCE, KeyCode::new(0xff, 3), false);
        let expected = if output == KeyCode(0) {
            vec![]
        } else {
            vec![(output, true), (output, false)]
        };
        assert_eq!(keys(&mut r), expected);
        assert!(r.key_refs.is_empty());
    }
}

#[test]
fn enabled_fn_follows_focus_and_releases_previous_target_on_departure() {
    let mut r = router(Os::MacOS);
    r.test_connect(SOURCE, 0);
    r.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
    let mut s = InputTransform::initial("macos");
    s.windows.keyboard = custom(KeyCode::new(0xff, 3), KeyCode::RIGHT_CTRL);
    r.set_input_transforms([(ME, s)].into());
    physical(&mut r, KeyCode::new(0xff, 3), true);
    r.drain_outputs();
    r.holder = SOURCE;
    r.retarget_modifiers();
    assert!(r.drain_outputs().iter().any(|o| matches!(o, Output::Send {to, msg: Message::Input(InputMsg::Key {code,pressed:true}),..} if *to == SOURCE && *code == KeyCode::new(0xff,3))));
    r.holder = ME;
    r.retarget_modifiers();
    assert!(r.drain_outputs().iter().any(|o| matches!(o, Output::Send {to, msg: Message::Input(InputMsg::Key {code,pressed:false}),..} if *to == SOURCE && *code == KeyCode::new(0xff,3))));
    physical(&mut r, KeyCode::new(0xff, 3), false);
    assert!(r.key_refs.is_empty());
}

#[test]
fn disabled_fn_keeps_its_existing_capture_and_focus_behavior() {
    let mut r = router(Os::MacOS);
    r.test_connect(SOURCE, 0);
    assert_eq!(physical(&mut r, KeyCode::new(0xff, 3), true), Disposition::Pass);
    r.drain_outputs();
    r.holder = SOURCE;
    r.retarget_modifiers();
    assert!(!r.drain_outputs().iter().any(|o| matches!(o, Output::Send { msg: Message::Input(InputMsg::Key {code,..}),..} if *code == KeyCode::new(0xff,3))));
}

#[test]
fn none_is_dropped_at_source_but_source_shortcuts_and_escape_hold_still_work() {
    use crate::hotkey::{Chord, Mods};
    let mut r = router(Os::Windows);
    r.test_connect(SOURCE, 0);
    r.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
    r.holder = SOURCE;
    let a = KeyCode::keyboard(4);
    let mut s = InputTransform::initial("windows");
    s.windows.keyboard = KeyboardMapping {
        saved_custom: None,
        preset: KeyPreset::Custom,
        caps_tap_hold: None,
        table: [KeyCode::LEFT_CTRL, a, KeyCode::ESCAPE]
            .map(|from| KeyMapping {
                from,
                to: KeyCode::NONE,
            })
            .to_vec(),
    };
    r.set_input_transforms([(ME, s)].into());
    r.set_hotkeys(vec![HotkeyBinding {
        chord: Chord {
            mods: Mods::CTRL,
            key: a,
        },
        action: "home".into(),
    }]);
    assert_eq!(physical(&mut r, KeyCode::LEFT_CTRL, true), Disposition::Swallow);
    assert_eq!(physical(&mut r, a, true), Disposition::Swallow);
    let out = r.drain_outputs();
    assert!(
        out.iter()
            .any(|o| matches!(o,Output::Status(StatusEvent::Hotkey {action}) if action=="home"))
    );
    assert!(!out.iter().any(|o| matches!(
        o,
        Output::Send {
            msg: Message::Input(InputMsg::Key { .. }),
            ..
        }
    )));
    physical(&mut r, a, false);
    physical(&mut r, KeyCode::LEFT_CTRL, false);
    r.drain_outputs();
    physical(&mut r, KeyCode::ESCAPE, true);
    r.tick(1 + r.emergency_hold_us());
    assert_eq!(r.emergency(), Some(ME));
}

#[test]
fn none_mac_local_edges_are_swallowed_without_a_native_rewrite() {
    let mut r = router(Os::MacOS);
    let mut s = InputTransform::initial("macos");
    s.macos.keyboard = custom(KeyCode::LEFT_CTRL, KeyCode::NONE);
    r.set_input_transforms([(ME, s)].into());
    for pressed in [true, false] {
        assert_eq!(physical(&mut r, KeyCode::LEFT_CTRL, pressed), Disposition::Swallow);
        assert_eq!(r.local_rewrite(), None);
    }
    assert!(keys(&mut r).is_empty());
}

#[test]
fn changing_fn_toggle_during_a_press_still_releases_the_departed_target() {
    let mut r = router(Os::MacOS);
    r.test_connect(SOURCE, 0);
    r.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
    r.holder = SOURCE;
    let mut mapping = InputTransform::initial("macos");
    mapping.windows.keyboard = custom(KeyCode::APPLE_FN, KeyCode::LEFT_CTRL);
    r.set_input_transforms([(ME, mapping)].into());
    physical(&mut r, KeyCode::APPLE_FN, true);
    r.drain_outputs();
    r.set_input_transforms([(ME, InputTransform::initial("macos"))].into());
    r.holder = ME;
    r.retarget_modifiers();
    assert!(r.drain_outputs().iter().any(|o|matches!(o,Output::Send{to,msg:Message::Input(InputMsg::Key{code:KeyCode::APPLE_FN,pressed:false}),..} if *to==SOURCE)));
    physical(&mut r, KeyCode::APPLE_FN, false);
    assert!(r.key_refs.is_empty());
}

fn fn_row_pair(output: KeyCode) -> (Router, Router) {
    let mut source = router(Os::MacOS);
    source.cfg.capture_reports_key_repeat = true;
    source.test_connect(SOURCE, 0);
    source.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
    source.holder = SOURCE;
    let mut target = Router::new(
        RouterConfig::new(
            oink_foundation::session::Boot {
                device_id: SOURCE,
                nonce: [2; 16],
            },
            "target",
            Os::Windows,
        ),
        Arc::new(crate::SimpleLayout::new()),
    );
    target.test_connect(ME, 0);
    target.peers.get_mut(&ME).unwrap().os = Os::MacOS;
    target.epoch = 1;
    target.focus_scope = Some(target.new_focus_scope());
    target.focus_joined = true;
    target.fresh_join = false;
    source.epoch = 1;
    source.claim = SOURCE;
    source.focus_scope = Some(source.new_focus_scope());
    source.focus_joined = true;
    source.fresh_join = false;
    let mut mapping = InputTransform::initial("macos");
    mapping.windows.keyboard = custom(KeyCode::APPLE_FN, output);
    source.set_input_transforms([(ME, mapping.clone())].into());
    target.set_input_transforms([(ME, mapping)].into());
    source.drain_outputs();
    target.drain_outputs();
    (source, target)
}

fn relay_keys(source: &mut Router, target: &mut Router) -> Vec<(KeyCode, bool)> {
    for output in source.drain_outputs() {
        if let Output::Send {
            to: SOURCE,
            msg: Message::Input(input),
            ..
        } = output
        {
            target.receive_message(ME, Message::Input(input), 1);
        }
    }
    keys(target)
}

fn row_codes() -> Vec<KeyCode> {
    (0x3a..=0x45)
        .map(KeyCode::keyboard)
        .chain((0x7f..=0x81).map(KeyCode::keyboard))
        .chain(
            [
                0x6f, 0x70, 0x79, 0x7a, 0x7c, 0xe2, 0xe9, 0xea, 0xcd, 0xb5, 0xb6, 0xb3, 0xb4,
            ]
            .map(|u| KeyCode::new(KeyCode::PAGE_CONSUMER, u)),
        )
        .collect()
}

#[test]
fn fn_row_fn_first_releases_each_modifier_before_the_row_and_stays_released() {
    for modifier in (0xe0..=0xe7).map(KeyCode::keyboard) {
        for row in row_codes() {
            let (mut source, mut target) = fn_row_pair(modifier);
            physical(&mut source, KeyCode::APPLE_FN, true);
            assert_eq!(relay_keys(&mut source, &mut target), [(modifier, true)]);
            physical(&mut source, row, true);
            let mut expected = vec![(modifier, false)];
            if !row.is_brightness() {
                expected.push((row, true));
            }
            assert_eq!(relay_keys(&mut source, &mut target), expected, "{row:?}");
            for code in [row, KeyCode::APPLE_FN, row, KeyCode::APPLE_FN] {
                physical(&mut source, code, true);
                assert!(!relay_keys(&mut source, &mut target).iter().any(|(k, _)| *k == modifier));
            }
            physical(&mut source, row, false);
            relay_keys(&mut source, &mut target);
            physical(&mut source, KeyCode::APPLE_FN, true);
            assert!(relay_keys(&mut source, &mut target).is_empty());
            physical(&mut source, KeyCode::APPLE_FN, false);
            assert!(relay_keys(&mut source, &mut target).is_empty());
            physical(&mut source, KeyCode::APPLE_FN, true);
            physical(&mut source, KeyCode::APPLE_FN, false);
            assert_eq!(
                relay_keys(&mut source, &mut target),
                [(modifier, true), (modifier, false)]
            );
            assert!(target.key_refs.is_empty());
        }
    }
}

#[test]
fn fn_row_row_first_and_both_release_orders_do_not_rearm_held_fn() {
    for row in row_codes() {
        for fn_released_first in [false, true] {
            let modifier = KeyCode::RIGHT_ALT;
            let (mut source, mut target) = fn_row_pair(modifier);
            physical(&mut source, row, true);
            relay_keys(&mut source, &mut target);
            physical(&mut source, KeyCode::APPLE_FN, true);
            assert!(relay_keys(&mut source, &mut target).is_empty(), "{row:?}");
            let release_order = if fn_released_first {
                [KeyCode::APPLE_FN, row]
            } else {
                [row, KeyCode::APPLE_FN]
            };
            physical(&mut source, release_order[0], false);
            relay_keys(&mut source, &mut target);
            // Repeated Fn or a new Fn press while the row is still held cannot rearm it.
            physical(&mut source, KeyCode::APPLE_FN, true);
            assert!(relay_keys(&mut source, &mut target).is_empty());
            physical(&mut source, release_order[1], false);
            relay_keys(&mut source, &mut target);
            physical(&mut source, KeyCode::APPLE_FN, false);
            assert!(relay_keys(&mut source, &mut target).is_empty());
            physical(&mut source, KeyCode::APPLE_FN, true);
            physical(&mut source, KeyCode::APPLE_FN, false);
            assert_eq!(
                relay_keys(&mut source, &mut target),
                [(modifier, true), (modifier, false)]
            );
        }
    }
}

#[test]
fn fn_row_cancellation_survives_crossings_without_releasing_another_device() {
    let modifier = KeyCode::RIGHT_CTRL;
    let (mut source, mut target) = fn_row_pair(modifier);
    let other = DeviceId([3; 32]);
    target.test_connect(other, 0);
    target.peers.get_mut(&other).unwrap().os = Os::MacOS;
    target
        .input_transforms
        .insert(other, target.input_transforms[&ME].clone());
    target.target_key(other, KeyCode::APPLE_FN, true);
    assert_eq!(keys(&mut target), [(modifier, true)]);
    physical(&mut source, KeyCode::APPLE_FN, true);
    assert!(relay_keys(&mut source, &mut target).is_empty());
    physical(&mut source, KeyCode::keyboard(0x3a), true);
    assert_eq!(relay_keys(&mut source, &mut target), [(KeyCode::keyboard(0x3a), true)]);
    source.holder = ME;
    source.retarget_modifiers();
    source.holder = SOURCE;
    source.retarget_modifiers();
    assert!(relay_keys(&mut source, &mut target).is_empty());
    target.target_key(other, KeyCode::APPLE_FN, false);
    assert_eq!(keys(&mut target), [(modifier, false)]);
    physical(&mut source, KeyCode::APPLE_FN, false);
    physical(&mut source, KeyCode::keyboard(0x3a), false);
    assert_eq!(relay_keys(&mut source, &mut target), [(KeyCode::keyboard(0x3a), false)]);
    assert!(target.key_refs.is_empty());
}

#[test]
fn fn_row_disabled_mapping_keeps_existing_fn_edges() {
    let (mut source, _) = fn_row_pair(KeyCode::LEFT_CTRL);
    source.set_input_transforms([(ME, InputTransform::initial("macos"))].into());
    let fn_edges = |r: &mut Router| {
        r.drain_outputs()
            .into_iter()
            .filter_map(|o| match o {
                Output::Send {
                    msg:
                        Message::Input(InputMsg::Key {
                            code: KeyCode::APPLE_FN,
                            pressed,
                        }),
                    ..
                } => Some(pressed),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    physical(&mut source, KeyCode::APPLE_FN, true);
    assert_eq!(fn_edges(&mut source), [true]);
    physical(&mut source, KeyCode::keyboard(0x3a), true);
    physical(&mut source, KeyCode::keyboard(0x3a), false);
    assert!(fn_edges(&mut source).is_empty());
    physical(&mut source, KeyCode::APPLE_FN, false);
    assert_eq!(fn_edges(&mut source), [false]);
}

#[test]
fn fn_row_unrelated_keys_remote_input_and_non_mac_sources_do_not_cancel() {
    let modifier = KeyCode::LEFT_CTRL;
    for code in [KeyCode::keyboard(4), KeyCode::keyboard(0x68), KeyCode::new(12, 0x123)] {
        let (mut source, mut target) = fn_row_pair(modifier);
        physical(&mut source, KeyCode::APPLE_FN, true);
        relay_keys(&mut source, &mut target);
        physical(&mut source, code, true);
        assert!(!relay_keys(&mut source, &mut target).contains(&(modifier, false)));
    }
    let (mut source, mut target) = fn_row_pair(modifier);
    physical(&mut source, KeyCode::APPLE_FN, true);
    relay_keys(&mut source, &mut target);
    // Remote injection never enters the physical source chord tracker.
    source.target_key(SOURCE, KeyCode::keyboard(0x3a), true);
    assert!(!relay_keys(&mut source, &mut target).contains(&(modifier, false)));
    source.cfg.os = Os::Windows;
    physical(&mut source, KeyCode::keyboard(0x3b), true);
    assert!(!relay_keys(&mut source, &mut target).contains(&(modifier, false)));
}

#[test]
fn fn_row_brightness_observation_keeps_every_transition_native() {
    let (mut source, mut target) = fn_row_pair(KeyCode::LEFT_CTRL);
    for code in row_codes().into_iter().filter(|code| code.is_brightness()) {
        for pressed in [true, true, false] {
            assert_eq!(physical(&mut source, code, pressed), Disposition::Pass);
            assert!(relay_keys(&mut source, &mut target).is_empty());
            assert_eq!(source.keys.get(&code), pressed.then_some(&vec![Target::Local]));
        }
    }
}

#[test]
fn fn_row_native_local_fn_edges_stay_native_without_rearming_on_crossing() {
    let (mut source, mut target) = fn_row_pair(KeyCode::LEFT_CTRL);
    source.holder = ME;
    assert_eq!(physical(&mut source, KeyCode::APPLE_FN, true), Disposition::Pass);
    assert_eq!(physical(&mut source, KeyCode::new(12, 0x6f), true), Disposition::Pass);
    assert!(source.local_rewrite().is_none());
    assert!(!source.drain_outputs().iter().any(|o| matches!(o, Output::Inject(_))));
    source.holder = SOURCE;
    source.retarget_modifiers();
    assert!(relay_keys(&mut source, &mut target).is_empty());
    assert_eq!(physical(&mut source, KeyCode::APPLE_FN, false), Disposition::Pass);
    assert!(relay_keys(&mut source, &mut target).is_empty());
}

#[test]
fn passed_modifier_reconciles_before_remote_snapshot_and_clears_source_ledgers() {
    let mut source = router(Os::Windows);
    source.test_connect(SOURCE, 0);
    assert_eq!(physical(&mut source, KeyCode::LEFT_GUI, true), Disposition::Pass);
    source.drain_outputs();
    source.set_modifier_release_probe(Arc::new(|mask| {
        assert_eq!(mask, 8);
        8
    }));
    source.holder = SOURCE;
    source.retarget_modifiers();
    let out = source.drain_outputs();
    assert!(!out.iter().any(|o| matches!(
        o,
        Output::Send {
            msg: Message::Input(InputMsg::Key {
                code: KeyCode::LEFT_GUI,
                ..
            }),
            ..
        }
    )));
    assert!(!out.iter().any(|o| matches!(o, Output::Inject(InjectEvent::Key { .. }))));
    assert!(!source.keys.contains_key(&KeyCode::LEFT_GUI));
    assert!(!source.physical_keys.contains(&KeyCode::LEFT_GUI));
    assert!(!source.lock_escape_keys.contains(&KeyCode::LEFT_GUI));
    assert!(!source.keyboard_pointer_modifiers().contains(&KeyCode::LEFT_GUI));
    // No second native release, and a genuine new press is a new route.
    assert_eq!(physical(&mut source, KeyCode::LEFT_GUI, false), Disposition::Pass);
    assert_eq!(physical(&mut source, KeyCode::LEFT_GUI, true), Disposition::Swallow);
}

#[test]
fn passed_modifier_release_retires_old_remote_before_new_destination() {
    let mut source = router(Os::Windows);
    source.test_connect(SOURCE, 0);
    physical(&mut source, KeyCode::LEFT_GUI, true);
    source.holder = SOURCE;
    source.retarget_modifiers();
    source.drain_outputs();
    source.set_modifier_release_probe(Arc::new(|mask| mask));
    source.holder = ME;
    source.retarget_modifiers();
    let out = source.drain_outputs();
    assert_eq!(
        out.iter()
            .filter(|o| matches!(
                o,
                Output::Send {
                    to: SOURCE,
                    msg: Message::Input(InputMsg::Key {
                        code: KeyCode::LEFT_GUI,
                        pressed: false
                    }),
                    ..
                }
            ))
            .count(),
        1
    );
    assert!(!out.iter().any(|o| matches!(o, Output::Inject(InjectEvent::Key { .. }))));
    source.retarget_modifiers();
    assert!(!source.drain_outputs().iter().any(|o| matches!(
        o,
        Output::Send {
            msg: Message::Input(InputMsg::Key { .. }),
            ..
        }
    )));
}

#[test]
fn modifier_probe_does_not_run_on_ticks_or_for_swallowed_remote_presses() {
    let mut source = router(Os::Windows);
    source.test_connect(SOURCE, 0);
    physical(&mut source, KeyCode::LEFT_GUI, true);
    source.set_modifier_release_probe(Arc::new(|_| panic!("not a retarget boundary")));
    source.tick(1_000_000);
    source.drain_outputs();
    source.set_modifier_release_probe(Arc::new(|_| 0));
    source.holder = SOURCE;
    source.retarget_modifiers();
    assert!(source.keys.contains_key(&KeyCode::LEFT_GUI));
    physical(&mut source, KeyCode::LEFT_GUI, false);
    physical(&mut source, KeyCode::LEFT_GUI, true);
    source.set_modifier_release_probe(Arc::new(|_| panic!("swallowed DOWN is not async-observable")));
    source.holder = ME;
    source.retarget_modifiers();
    assert!(source.keys.contains_key(&KeyCode::LEFT_GUI));
}

#[test]
fn replacement_up_retires_local_routes_and_their_physical_observations() {
    for code in [KeyCode::LEFT_GUI, KeyCode::keyboard(4), KeyCode::ESCAPE] {
        let mut source = router(Os::Windows);
        source.test_connect(SOURCE, 0);
        assert_eq!(physical(&mut source, code, true), Disposition::Pass);
        let release = CapturedEvent {
            event: InputEvent::Key { code, pressed: false },
            physical: false,
            source: oink_foundation::input::SourceKind::Unknown,
            time_us: 1,
            cursor: None,
        };
        assert_eq!(source.on_local_event(&release, 1), Disposition::Pass);
        source.holder = SOURCE;
        source.retarget_modifiers();
        assert!(!source.drain_outputs().iter().any(|o| matches!(o,
            Output::Send { msg: Message::Input(InputMsg::Key { code: sent, .. }), .. } if *sent == code
        )));
        assert!(source.heartbeat_messages(SOURCE).iter().all(|m| !matches!(m,
            Message::Input(InputMsg::HeldSync { keys, .. }) if keys.contains(&code)
        )));
        assert!(!source.keys.contains_key(&code));
        assert!(!source.physical_keys.contains(&code));
        assert!(!source.lock_escape_keys.contains(&code));
        assert!(!source.keyboard_pointer_modifiers().contains(&code));
        if code == KeyCode::ESCAPE {
            assert!(source.esc_down_at.is_none());
        }
    }
}

fn replacement_up(source: &mut Router, code: KeyCode) -> Disposition {
    source.on_local_event(
        &CapturedEvent {
            event: InputEvent::Key { code, pressed: false },
            physical: false,
            source: SourceKind::Unknown,
            time_us: 2,
            cursor: None,
        },
        2,
    )
}

#[test]
fn replacement_up_clears_remote_and_crossed_modifier_observations_including_gap() {
    for crossed in [false, true] {
        let mut source = router(Os::Windows);
        source.test_connect(SOURCE, 0);
        source.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
        source.fresh_join = false;
        let code = KeyCode::LEFT_CTRL;
        let disposition = if crossed {
            Disposition::Pass
        } else {
            Disposition::Swallow
        };
        if !crossed {
            source.holder = SOURCE;
        }
        assert_eq!(physical(&mut source, code, true), disposition);
        source.holder = SOURCE;
        source.retarget_modifiers();
        assert!(source.keys[&code].contains(&Target::Remote(SOURCE)));
        source.gap_input.modifiers.insert((ME, code), SOURCE);
        source.gap_input.modifiers.insert((SOURCE, code), ME);
        source.drain_outputs();
        assert_eq!(replacement_up(&mut source, code), disposition);
        assert!(!source.keys.contains_key(&code));
        assert!(!source.physical_keys.contains(&code));
        assert!(!source.lock_escape_keys.contains(&code));
        assert!(!source.keyboard_pointer_modifiers().contains(&code));
        assert!(!source.gap_input.modifiers.contains_key(&(ME, code)));
        assert!(source.gap_input.modifiers.contains_key(&(SOURCE, code)));
        assert_eq!(source.drain_outputs().iter().filter(|o| matches!(o,
            Output::Send {to: SOURCE, msg: Message::Input(InputMsg::Key {code: sent, pressed: false}), ..} if *sent == code
        )).count(), 1);
        assert!(source.heartbeat_messages(SOURCE).iter().all(|m| !matches!(m,
            Message::Input(InputMsg::HeldSync { keys, .. }) if keys.contains(&code)
        )));
    }
}

#[test]
fn replacement_up_releases_the_original_mapping_only_after_the_last_source() {
    thread_local! {
        static EDGES: std::cell::RefCell<Vec<(KeyCode, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let code = KeyCode::LEFT_CTRL;
    for original in [code, KeyCode::LEFT_GUI] {
        for peer_first in [true, false] {
            let mut r = router(Os::Windows);
            r.test_connect(SOURCE, 0);
            r.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
            r.set_injected_key_observer(|key, held| EDGES.with_borrow_mut(|edges| edges.push((key, held))));
            // Even the identity Ctrl is locally injected alongside a remap.
            let mut transform = InputTransform::initial("windows");
            transform.windows.keyboard = custom(KeyCode::LEFT_GUI, code);
            r.set_local_input_transform(transform);
            if peer_first {
                r.target_key(SOURCE, code, true);
            }
            assert_eq!(physical(&mut r, original, true), Disposition::Swallow);
            if !peer_first {
                r.target_key(SOURCE, code, true);
            }
            assert_eq!(keys(&mut r), [(code, true)]);
            assert_eq!(r.key_refs[&code], 2);
            r.set_local_input_transform(InputTransform::initial("windows"));
            assert_eq!(replacement_up(&mut r, original), Disposition::Swallow);
            assert!(!r.keys.contains_key(&original));
            assert!(!r.physical_keys.contains(&original));
            assert!(!r.held[&ME].keys.contains_key(&original));
            assert_eq!(r.key_refs[&code], 1);
            EDGES.with_borrow(|edges| assert_eq!(edges.as_slice(), [(code, true)]));
            assert!(keys(&mut r).is_empty());
            r.target_key(SOURCE, code, false);
            assert_eq!(keys(&mut r), [(code, false)]);
            assert!(!r.key_refs.contains_key(&code));
            assert_eq!(EDGES.take(), [(code, true), (code, false)]);
        }
    }
}

#[test]
fn remapped_voice_modifier_does_not_replay_on_snapshot_repeat_focus_or_mapping_change() {
    let mut b = router(Os::Windows);
    b.test_connect(SOURCE, 0);
    b.peers.get_mut(&SOURCE).unwrap().os = Os::Windows;
    b.fresh_join = false;
    let code = KeyCode::keyboard(4);
    let mut transform = InputTransform::initial("windows");
    transform.windows.keyboard = custom(code, KeyCode::RIGHT_ALT);
    b.set_input_transforms([(SOURCE, transform)].into());
    let press = |b: &mut Router, pressed| {
        b.remote_press(
            SOURCE,
            SOURCE,
            0,
            HeldItem::Key(code),
            pressed,
            InputMsg::Key { code, pressed },
        );
    };
    press(&mut b, true);
    assert_eq!(keys(&mut b), [(KeyCode::RIGHT_ALT, true)]);
    // The receiver's IME can change native state without an input message.
    b.held_sync(SOURCE, SOURCE, &[code], &[]);
    b.remote_repeat(SOURCE, 0, code, 1, InputMsg::KeyRepeat { code, n: 1 });
    b.become_source(2, SOURCE);
    b.become_holder(3, None);
    b.set_input_transforms(Default::default());
    press(&mut b, true);
    b.remote_repeat(SOURCE, 0, code, 2, InputMsg::KeyRepeat { code, n: 2 });
    assert!(keys(&mut b).is_empty());
    press(&mut b, false);
    assert_eq!(keys(&mut b), [(KeyCode::RIGHT_ALT, false)]);
    b.held_sync(SOURCE, SOURCE, &[code], &[]);
    press(&mut b, false);
    assert!(keys(&mut b).is_empty());
    assert!(!b.is_held(SOURCE, HeldItem::Key(code)));
    assert!(b.key_refs.is_empty());
}

#[test]
fn windows_num_lock_stays_native_across_focus_changes_even_with_other_mappings() {
    let mut r = router(Os::Windows);
    r.fresh_join = false;
    r.test_connect(SOURCE, 0);
    r.peers.get_mut(&SOURCE).unwrap().os = Os::MacOS;
    let mut s = InputTransform::initial("windows");
    s.windows.keyboard = custom(KeyCode::LEFT_CTRL, KeyCode::LEFT_ALT);
    r.set_local_input_transform(s);
    for next in [SOURCE, ME] {
        assert_eq!(physical(&mut r, NUM_LOCK, true), Disposition::Pass);
        r.holder = next;
        r.retarget_modifiers();
        assert_eq!(physical(&mut r, NUM_LOCK, true), Disposition::Pass);
        assert_eq!(r.keys[&NUM_LOCK], [Target::Local]);
        assert!(r.heartbeat_messages(SOURCE).iter().all(|m| !matches!(m,
            Message::Input(InputMsg::HeldSync { keys, .. }) if keys.contains(&NUM_LOCK)
        )));
        assert_eq!(physical(&mut r, NUM_LOCK, false), Disposition::Pass);
        assert!(!r.keys.contains_key(&NUM_LOCK));
        assert!(!r.physical_keys.contains(&NUM_LOCK));
        assert!(!r.drain_outputs().iter().any(|o| matches!(
            o,
            Output::Send {
                msg: Message::Input(InputMsg::Key { .. } | InputMsg::KeyRepeat { .. }),
                ..
            } | Output::Inject(InjectEvent::Key { .. })
        )));
    }
}

#[test]
fn legacy_num_lock_is_silent_but_mac_clear_and_explicit_key_maps_still_work() {
    let digit = KeyCode::keyboard(0x60);
    for source in [Os::Windows, Os::MacOS] {
        for target in [Os::Windows, Os::MacOS] {
            let mut r = router(target);
            r.test_connect(SOURCE, 0);
            r.peers.get_mut(&SOURCE).unwrap().os = source;
            r.target_key(SOURCE, NUM_LOCK, true);
            r.remote_repeat(SOURCE, 0, NUM_LOCK, 1, InputMsg::KeyRepeat { code: NUM_LOCK, n: 1 });
            r.target_key(SOURCE, NUM_LOCK, false);
            if source == Os::MacOS && target == Os::MacOS {
                assert_eq!(keys(&mut r), [(NUM_LOCK, true), (NUM_LOCK, true), (NUM_LOCK, false)]);
            } else {
                assert!(keys(&mut r).is_empty());
            }
            for (from, to) in [(NUM_LOCK, digit), (digit, NUM_LOCK)] {
                let mut s = InputTransform::default();
                s.overrides.push(TargetOverride {
                    target: ME,
                    reverse_wheel: None,
                    keyboard: Some(custom(from, to)),
                });
                r.set_input_transforms([(SOURCE, s)].into());
                r.target_key(SOURCE, from, true);
                r.set_input_transforms(HashMap::new());
                r.target_key(SOURCE, from, false);
                assert_eq!(keys(&mut r), [(to, true), (to, false)]);
                assert!(r.key_refs.is_empty());
            }
        }
    }
}

#[test]
fn num_lock_and_numpad_hotkeys_and_target_overrides_precede_default_routing() {
    for (code, name) in [(NUM_LOCK, "NumLock"), (KeyCode::keyboard(0x60), "Numpad8")] {
        let mut r = router(Os::Windows);
        r.test_connect(SOURCE, 0);
        r.holder = SOURCE;
        r.fresh_join = false;
        let mut s = InputTransform::default();
        s.overrides.push(TargetOverride {
            target: SOURCE,
            reverse_wheel: None,
            keyboard: Some(custom(code, KeyCode::ESCAPE)),
        });
        r.set_local_input_transform(s);
        r.set_hotkeys(vec![HotkeyBinding {
            chord: crate::Chord::parse(&[name]).unwrap(),
            action: "test".into(),
        }]);
        for pressed in [true, true, false] {
            assert_eq!(physical(&mut r, code, pressed), Disposition::Swallow);
        }
        let out = r.drain_outputs();
        assert_eq!(
            out.iter()
                .filter(|o| matches!(o, Output::Status(StatusEvent::Hotkey { .. })))
                .count(),
            1
        );
        assert!(!out.iter().any(|o| matches!(
            o,
            Output::Send {
                msg: Message::Input(InputMsg::Key { .. }),
                ..
            }
        )));
        r.set_hotkeys(Vec::new());
        assert_eq!(physical(&mut r, code, true), Disposition::Swallow);
        r.set_local_input_transform(InputTransform::default());
        r.holder = ME;
        assert_eq!(physical(&mut r, code, false), Disposition::Swallow);
        let sent: Vec<_> = r
            .drain_outputs()
            .into_iter()
            .filter_map(|o| match o {
                Output::Send {
                    to: SOURCE,
                    msg: Message::Input(InputMsg::Key { code, pressed }),
                    ..
                } => Some((code, pressed)),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [(code, true), (code, false)]);
        assert!(!r.keys.contains_key(&code));

        let mut disabled = InputTransform::initial("windows");
        disabled.windows.keyboard = custom(code, KeyCode::NONE);
        r.set_local_input_transform(disabled);
        for pressed in [true, false] {
            assert_eq!(physical(&mut r, code, pressed), Disposition::Swallow);
        }
        assert!(keys(&mut r).is_empty());
    }
}
