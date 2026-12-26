use super::tests::{click, group, group_for, pump};
use super::*;
// Same reliable, duplicate-delivering network as the local click tests. Rebuild
// a single router at a time so other members retain their old focus proofs.
fn restart(g: &mut [Router], index: usize) {
    restart_with(g, index, |_| {});
}
fn restart_with(g: &mut [Router], index: usize, before_attach: impl FnOnce(&mut Router)) {
    let r = &g[index];
    let id = r.me();
    let mut fresh = Router::new(r.cfg.clone(), r.layout.clone());
    fresh.cfg.settings.mouse_mode = InputMode::Shared;
    fresh.set_local_displays(r.displays.clone());
    fresh.set_cursor(Point::new(400., 300.));
    before_attach(&mut fresh);
    for other in g.iter_mut().filter(|r| r.me() != id) {
        other.detach_input(id);
        let peer = other.me();
        assert!(other.attach_input(fresh.cfg.boot, fresh.session, true, false, Default::default(), 1));
        assert!(fresh.attach_input(other.cfg.boot, other.session, true, false, Default::default(), 1));
        other.set_peer_local_click(id, true);
        fresh.set_peer_local_click(peer, true);
    }
    g[index] = fresh;
    pump(g, false);
}

fn physical(r: &mut Router, event: InputEvent, cursor: Option<Point>) -> Disposition {
    r.on_local_event(
        &CapturedEvent {
            source: match event {
                InputEvent::Key { .. } => SourceKind::Keyboard,
                InputEvent::Gesture(_) => SourceKind::Touchpad,
                _ => SourceKind::Mouse,
            },
            event,
            physical: true,
            time_us: 10,
            cursor,
        },
        10,
    )
}
fn key_edge(r: &mut Router, pressed: bool) -> Disposition {
    physical(
        r,
        InputEvent::Key {
            code: KeyCode::keyboard(4),
            pressed,
        },
        None,
    )
}
fn motion(r: &mut Router, x: f64) -> Disposition {
    physical(
        r,
        InputEvent::PointerDelta { dx: 55., dy: 0. },
        Some(Point::new(x, 300.)),
    )
}
fn assert_independent(r: &Router, holder: DeviceId) {
    assert!(r.fresh_join_pending());
    assert_eq!(r.focus().holder, holder);
    assert!(!r.source_foreground_capture());
    assert!(!r.out.iter().any(|o| matches!(
        o,
        Output::SetMode(CaptureMode::Remote { .. })
            | Output::RestoreLocal { .. }
            | Output::Inject(InjectEvent::MoveTo { .. })
    )));
}

#[test]
fn fresh_join_restart_keyboard_follows_before_and_after_legacy_resume() {
    let mut g = group();
    let a = g[0].me();
    restart(&mut g, 2);
    let c = g[2].me();
    let old = g[0].focus_claim();
    assert_eq!(motion(&mut g[2], 455.), Disposition::Pass);
    assert_eq!(g[2].focus_claim(), old);
    for resumed in [false, true] {
        if resumed {
            // 0.3.7 expands scope on activity and then gossips the same claim.
            let scope = g[0].new_focus_scope();
            g[2].input_message(
                a,
                Message::Control(ControlMsg::FocusResume {
                    epoch: old.0,
                    holder: a,
                    scope: scope.clone(),
                }),
                2,
            );
            g[0].focus_scope = Some(scope);
            g[0].send_focus_state(c);
            pump(&mut g, false);
        }
        assert_independent(&g[2], a);
        assert_eq!(key_edge(&mut g[2], true), Disposition::Swallow);
        pump(&mut g, false);
        assert!(g[0].is_held(c, HeldItem::Key(KeyCode::keyboard(4))));
        assert_eq!(key_edge(&mut g[2], false), Disposition::Swallow);
        pump(&mut g, false);
        assert!(!g[0].is_held(c, HeldItem::Key(KeyCode::keyboard(4))));
        assert_eq!(g[2].focus_claim(), old);
        assert_independent(&g[2], a);
    }
    g[0].move_pointer_to(c).unwrap();
    pump(&mut g, false);
    assert!(g.iter().all(|r| r.holder == c && !r.fresh_join_pending()));
}

#[test]
fn fresh_join_simultaneous_start_and_legacy_first_claim() {
    for legacy in [false, true] {
        let mut g = group_for(&[DeviceId([1; 32]), DeviceId([2; 32])]);
        for r in &mut g {
            r.begin_group_join();
            r.cfg.settings.mouse_mode = InputMode::Shared;
            r.out.clear();
        }
        restart(&mut g, 1);
        for r in &mut g {
            assert_eq!(key_edge(r, true), Disposition::Pass);
            assert_eq!(motion(r, 455.), Disposition::Pass);
            assert_eq!(r.epoch, 0);
        }
        let a = g[0].me();
        if legacy {
            // 0.3.7's first motion publishes its own ordinary FocusState.
            g[0].reclaim_focus(None);
        } else {
            assert_eq!(click(&mut g[0]), Disposition::Pass);
        }
        pump(&mut g, false);
        assert!(!g[0].fresh_join_pending());
        assert_independent(&g[1], a);
        for r in &mut g {
            assert_eq!(
                key_edge(r, false),
                Disposition::Pass,
                "UP belongs to original local DOWN"
            );
        }
        assert_eq!(key_edge(&mut g[1], true), Disposition::Swallow);
        let b = g[1].me();
        assert_eq!(click(&mut g[1]), Disposition::Pass);
        pump(&mut g, false);
        assert!(g.iter().all(|r| r.holder == b && !r.fresh_join_pending()));
        assert_eq!(key_edge(&mut g[1], false), Disposition::Swallow);
        pump(&mut g, false);
        assert!(!g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
    }
}

fn adjacent_screens(g: &mut [Router]) {
    let b = g[1].me();
    let c = g[2].me();
    let mut adjacent = crate::SimpleLayout::new();
    for (i, id) in [b, c].into_iter().enumerate() {
        adjacent.add_screen(
            ScreenId::new(id, "screen"),
            Rect::new(0., 0., 1000., 600.),
            Rect::new(i as f64 * 250., 0., 250., 150.),
        );
    }
    g[1].set_layout(Arc::new(adjacent));
}

#[test]
fn fresh_join_first_motion_crosses_once_and_same_instance_rejoins() {
    let mut g = group();
    restart(&mut g, 1);
    let b = g[1].me();
    let c = g[2].me();
    let epoch = g[0].epoch;
    adjacent_screens(&mut g);
    assert_eq!(motion(&mut g[1], 999.), Disposition::Swallow);
    assert!(
        g[1].out
            .iter()
            .any(|o| matches!(o, Output::SetMode(CaptureMode::Remote { .. })))
    );
    pump(&mut g, false);
    assert!(
        g.iter()
            .all(|r| r.focus_claim() == (epoch + 1, c) && !r.fresh_join_pending())
    );
    let session = g[1].session;
    g[1].detach_input(c);
    g[2].detach_input(b);
    // Motion still in progress during a network flap must not require a
    // second crossing. The source recovers only the same destination session.
    assert_eq!(motion(&mut g[1], 500.), Disposition::Pass);
    let boot = g[2].cfg.boot;
    let instance = g[2].session;
    assert!(g[1].attach_input(boot, instance, true, false, Default::default(), 3));
    let boot = g[1].cfg.boot;
    assert!(g[2].attach_input(boot, session, true, false, Default::default(), 3));
    pump(&mut g, false);
    assert_eq!(g[1].session, session);
    assert_eq!(g[1].holder, c);
    assert!(!g[1].fresh_join_pending());
}

#[test]
fn fresh_join_click_scroll_gesture_and_touch_beat_pin_or_game() {
    for game in [false, true] {
        for action in 0..4 {
            let mut g = group();
            restart(&mut g, 1);
            if game {
                g[0].set_game_mode(GameMode::On);
            } else {
                g[0].set_locked(true);
            }
            pump(&mut g, false);
            assert!(g[0].focus_pinned());
            assert_eq!(motion(&mut g[1], 455.), Disposition::Pass);
            physical(&mut g[1], InputEvent::RawPointerDelta { dx: 1., dy: 0. }, None);
            assert!(!g[1].out.iter().any(|o| matches!(
                o,
                Output::Send {
                    msg: Message::Input(_),
                    ..
                }
            )));
            assert_independent(&g[1], g[0].me());
            let b = g[1].me();
            match action {
                0 => assert_eq!(click(&mut g[1]), Disposition::Pass),
                1 => assert_eq!(
                    physical(
                        &mut g[1],
                        InputEvent::Scroll {
                            dx: 0.,
                            dy: 1.,
                            unit: ScrollUnit::Line,
                            phase: ScrollPhase::None,
                            wheel_steps: None,
                            inverted: None
                        },
                        None
                    ),
                    Disposition::Pass
                ),
                2 => assert_eq!(
                    physical(&mut g[1], InputEvent::Gesture(Gesture::SmartMagnify), None),
                    Disposition::Pass
                ),
                _ => g[1].observe_local_touch(Point::new(120., 240.), true),
            }
            pump(&mut g, false);
            assert!(
                g.iter()
                    .all(|r| r.holder == b && !r.locked() && !r.fresh_join_pending())
            );
            assert!(!g[0].game_mode().active);
        }
    }
}

#[test]
fn fresh_join_rejected_click_keeps_waiting_for_new_down() {
    let mut g = group();
    restart(&mut g, 1);
    let a = g[0].me();
    g[0].cfg.settings.mouse_mode = InputMode::Shared;
    g[0].set_dnd_available(true);
    g[0].cfg.settings.dnd = true;
    g[0].dnd_source_learned(oink_foundation::content::ClipId { origin: a, seq: 1 }, a, vec![]);
    g[0].out.clear();
    click(&mut g[1]);
    pump(&mut g, true);
    assert!(g[0].dnd_pointer_active());
    assert_independent(&g[1], a);
    g[0].dnd_abort("test drag finished");
    assert_eq!(
        physical(
            &mut g[1],
            InputEvent::Button {
                button: MouseButton::Right,
                pressed: false
            },
            None
        ),
        Disposition::Pass
    );
    motion(&mut g[1], 500.);
    pump(&mut g, false);
    assert_independent(&g[1], a);
    click(&mut g[1]);
    pump(&mut g, true);
    assert!(g.iter().all(|r| r.holder == g[1].me() && !r.local_click_reserved()));
}

#[test]
fn fresh_join_session_lock_pause_permissions_and_modes() {
    for gate in 0..6 {
        let mut g = group();
        restart(&mut g, 1);
        let a = g[0].me();
        let r = &mut g[1];
        match gate {
            0 => r.keyboard_session_locked(Some(true)),
            1 => r.set_paused(true),
            2 => r.set_capture_available(false),
            3 => r.detach_input(a),
            4 => r.cfg.settings.keyboard_mode = InputMode::Local,
            _ => r.set_keyboard_disabled(true),
        }
        for pressed in [true, false] {
            assert_eq!(
                key_edge(r, pressed),
                if gate == 5 {
                    Disposition::Swallow
                } else {
                    Disposition::Pass
                }
            );
        }
        assert!(!r.out.iter().any(|o| matches!(
            o,
            Output::Send {
                msg: Message::Input(InputMsg::Key { .. }),
                ..
            }
        )));
        assert!(r.fresh_join_pending());
    }
    for mode in [InputMode::Local, InputMode::Disabled] {
        let mut g = group();
        restart(&mut g, 1);
        let r = &mut g[1];
        r.cfg.settings.mouse_mode = mode;
        assert_eq!(
            motion(r, 999.),
            if mode == InputMode::Local {
                Disposition::Pass
            } else {
                Disposition::Swallow
            }
        );
        assert!(r.fresh_join_pending());
        assert_eq!(key_edge(r, true), Disposition::Swallow);
    }
}

#[test]
fn fresh_join_restarted_holder_cannot_inherit_old_focus_or_consume_stale_resume() {
    let mut g = group();
    let a = g[0].me();
    let b = g[1].me();
    let old = g[0].new_focus_scope();
    restart(&mut g, 0);
    assert_eq!(g[1].holder, b);
    assert_eq!(g[0].holder, a);
    g[0].input_message(
        b,
        Message::Control(ControlMsg::FocusResume {
            epoch: 10,
            holder: a,
            scope: old,
        }),
        10,
    );
    assert_independent(&g[0], a);
    assert_eq!(key_edge(&mut g[0], true), Disposition::Pass);
    assert_eq!(key_edge(&mut g[0], false), Disposition::Pass);
    g[1].cfg.settings.mouse_mode = InputMode::Shared;
    motion(&mut g[1], 400.);
    pump(&mut g, false);
    assert_independent(&g[0], b);
    assert_eq!(key_edge(&mut g[0], true), Disposition::Swallow);
    pump(&mut g, false);
    assert!(g[1].is_held(a, HeldItem::Key(KeyCode::keyboard(4))));
}

#[test]
fn fresh_join_old_and_new_source_resume_matrix() {
    // Exercise the v1 messages in both directions. A legacy receiver takes
    // the old become_source path on Resume; the sender cannot know its version.
    for legacy_holder in [false, true] {
        for legacy_source in [false, true] {
            let mut g = group_for(&[DeviceId([1; 32]), DeviceId([2; 32])]);
            restart(&mut g, 1);
            let a = g[0].me();
            let b = g[1].me();
            g[0].cfg.settings.mouse_mode = InputMode::Shared;
            let epoch = g[0].epoch;
            if legacy_source {
                // The old receiver learned the epoch but held its own keyboard
                // until an explicit resume carried its new session.
                g[1].holder = b;
                g[1].focus_joined = false;
            }
            if legacy_holder {
                let scope = g[0].new_focus_scope();
                g[0].focus_scope = Some(scope.clone());
                g[0].send(
                    b,
                    Message::Control(ControlMsg::FocusResume {
                        epoch,
                        holder: a,
                        scope,
                    }),
                );
            } else {
                motion(&mut g[0], 300.);
            }
            let resume = g[0]
                .drain_outputs()
                .into_iter()
                .find_map(|o| match o {
                    Output::Send {
                        to,
                        msg: Message::Control(ControlMsg::FocusResume { epoch, holder, scope }),
                        ..
                    } if to == b => Some((epoch, holder, scope)),
                    _ => None,
                })
                .unwrap();
            assert_eq!((resume.0, resume.1), (epoch, a));
            if legacy_source {
                // Model the 0.3.7 receiver's only policy difference. The
                // packet must pass all normal session and scope checks.
                g[1].receive_focus_resume(a, epoch, a, resume.2);
                assert!(g[1].scope_allows(g[1].focus_scope.as_ref(), a));
                g[1].become_source(epoch, a);
            } else {
                g[1].input_message(
                    a,
                    Message::Control(ControlMsg::FocusResume {
                        epoch,
                        holder: a,
                        scope: resume.2,
                    }),
                    20,
                );
            }
            assert_eq!(
                g[1].out
                    .iter()
                    .any(|o| matches!(o, Output::SetMode(CaptureMode::Remote { .. }))),
                legacy_source
            );
            assert_eq!(g[1].fresh_join_pending(), !legacy_source);
            assert_eq!(g[0].holder, a);
            assert_eq!(g[1].holder, a);
            assert_eq!(key_edge(&mut g[1], true), Disposition::Swallow);
            pump(&mut g, false);
            assert!(g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
            assert_eq!(key_edge(&mut g[1], false), Disposition::Swallow);
            pump(&mut g, false);
            assert!(!g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
        }
    }
}

#[test]
fn fresh_join_shortcut_to_existing_keyboard_holder_parks_only_on_departure() {
    let mut g = group();
    restart(&mut g, 1);
    let a = g[0].me();
    assert_independent(&g[1], a);
    g[1].move_pointer_to(a).unwrap();
    assert_eq!(
        g[1].out
            .iter()
            .filter(|o| matches!(o, Output::SetMode(CaptureMode::Remote { .. })))
            .count(),
        1
    );
    pump(&mut g, false);
    assert!(g.iter().all(|r| r.holder == a && !r.fresh_join_pending()));
}

#[test]
fn fresh_join_uncontrollable_holder_keeps_keys_local_and_releases_old_press() {
    let mut g = group();
    restart(&mut g, 1);
    let a = g[0].me();
    let b = g[1].me();
    let session = g[0].session;
    let boot = g[0].cfg.boot;
    assert_eq!(key_edge(&mut g[1], true), Disposition::Swallow);
    pump(&mut g, false);
    assert!(g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
    g[0].detach_input(b);
    g[1].detach_input(a);
    assert!(!g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
    assert_eq!(key_edge(&mut g[1], false), Disposition::Swallow);
    assert!(g[1].attach_input(boot, session, false, false, Default::default(), 20));
    let state = g[0].input_opening(false)[2].clone();
    g[1].input_message(a, state, 21);
    assert_eq!(key_edge(&mut g[1], true), Disposition::Pass);
    assert_eq!(key_edge(&mut g[1], false), Disposition::Pass);
    assert_independent(&g[1], b);
}

#[test]
fn fresh_join_button_already_held_is_not_a_click_and_incoming_entry_keeps_its_up_local() {
    let mut g = group();
    restart_with(&mut g, 1, |r| {
        assert_eq!(
            physical(
                r,
                InputEvent::Button {
                    button: MouseButton::Left,
                    pressed: true
                },
                Some(Point::new(400., 300.))
            ),
            Disposition::Pass
        );
        assert_eq!(key_edge(r, true), Disposition::Pass);
        assert!(r.fresh_join_pending() && !r.local_click_reserved());
    });
    let a = g[0].me();
    let b = g[1].me();
    assert_eq!(key_edge(&mut g[1], false), Disposition::Pass);
    assert_eq!(motion(&mut g[1], 999.), Disposition::Pass);
    assert_independent(&g[1], a);
    g[0].move_pointer_to(b).unwrap();
    pump(&mut g, false);
    assert!(!g[1].fresh_join_pending());
    assert_eq!(
        physical(
            &mut g[1],
            InputEvent::Button {
                button: MouseButton::Left,
                pressed: false
            },
            None
        ),
        Disposition::Pass
    );
    assert!(g[1].buttons.is_empty());
}

#[test]
fn fresh_join_lock_retires_held_keys_and_pause_keeps_independent_pointer() {
    let mut g = group();
    restart(&mut g, 1);
    let a = g[0].me();
    let b = g[1].me();
    assert_eq!(key_edge(&mut g[1], true), Disposition::Swallow);
    pump(&mut g, false);
    assert!(g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
    g[1].keyboard_session_locked(Some(true));
    pump(&mut g, false);
    assert!(!g[0].is_held(b, HeldItem::Key(KeyCode::keyboard(4))));
    assert_eq!(key_edge(&mut g[1], false), Disposition::Swallow);
    for pressed in [true, false] {
        assert_eq!(key_edge(&mut g[1], pressed), Disposition::Pass);
    }
    g[1].keyboard_session_locked(Some(false));
    for pressed in [true, false] {
        assert_eq!(key_edge(&mut g[1], pressed), Disposition::Swallow);
    }
    pump(&mut g, false);
    g[1].set_paused(true);
    assert_eq!(click(&mut g[1]), Disposition::Pass);
    assert!(!g[1].local_click_reserved());
    g[1].set_paused(false);
    assert_independent(&g[1], a);
    g[1].trigger_emergency();
    assert!(g[1].paused());
    assert_independent(&g[1], b);
}

#[test]
fn fresh_join_keyboard_tracks_third_party_handoff_without_moving_mouse() {
    let mut g = group();
    restart(&mut g, 2);
    let b = g[1].me();
    let c = g[2].me();
    let at = g[2].pointer.clone();
    g[0].move_pointer_to(b).unwrap();
    pump(&mut g, false);
    assert_independent(&g[2], b);
    assert_eq!(g[2].pointer, at);
    assert_eq!(key_edge(&mut g[2], true), Disposition::Swallow);
    pump(&mut g, false);
    assert!(g[1].is_held(c, HeldItem::Key(KeyCode::keyboard(4))));
    assert_eq!(key_edge(&mut g[2], false), Disposition::Swallow);
    pump(&mut g, false);
    assert!(!g[1].is_held(c, HeldItem::Key(KeyCode::keyboard(4))));
    assert_independent(&g[2], b);
}

#[test]
fn fresh_join_legacy_first_key_claim_takes_active_focus_but_leaves_new_third_cursor_alone() {
    let mut g = group();
    restart(&mut g, 1);
    restart(&mut g, 2);
    let b = g[1].me();
    let c = g[2].me();
    let epoch = g[0].epoch;
    // 0.3.7 calls reclaim_focus(None) on its first key. The other
    // two members see exactly the FocusState it emits.
    g[1].reclaim_focus(None);
    pump(&mut g, false);
    assert!(g.iter().all(|r| r.focus_claim() == (epoch + 1, b) && r.holder == b));
    assert_independent(&g[2], b);
    assert_eq!(key_edge(&mut g[2], true), Disposition::Swallow);
    pump(&mut g, false);
    assert!(g[1].is_held(c, HeldItem::Key(KeyCode::keyboard(4))));
    assert_eq!(key_edge(&mut g[2], false), Disposition::Swallow);
    pump(&mut g, false);
    assert!(!g[1].is_held(c, HeldItem::Key(KeyCode::keyboard(4))));
}

#[test]
fn fresh_join_live_stream_wake_retires_old_key_and_click_reservation() {
    let mut g = group();
    restart(&mut g, 1);
    let a = g[0].me();
    let b = g[1].me();
    let key = HeldItem::Key(KeyCode::keyboard(4));
    assert_eq!(key_edge(&mut g[1], true), Disposition::Swallow);
    pump(&mut g, false);
    assert!(g[0].is_held(b, key));
    let scope = g[1].new_focus_scope();
    g[0].local_click_receive(b, 11, b, scope, PREPARE);
    assert!(g[0].local_click_reserved());
    g[1].begin_group_join();
    let wake = g[1].input_opening(true)[2].clone();
    g[0].input_message(b, wake, 20);
    assert!(!g[0].is_held(b, key));
    assert!(!g[0].local_click_reserved());
    assert!(g[0].input_ready(b));
    assert_eq!(g[0].holder, a);
}

#[test]
fn fresh_join_explicit_pin_here_replaces_remote_pin() {
    let mut g = group();
    restart(&mut g, 1);
    let a = g[0].me();
    let b = g[1].me();
    g[0].set_locked(true);
    pump(&mut g, false);
    assert_independent(&g[1], a);
    assert_eq!(g[1].locked_device(), Some(a));
    g[1].lock_focus_to(b).unwrap();
    pump(&mut g, false);
    assert!(g.iter().all(|r| r.holder == b && r.locked_device() == Some(b)));
}

#[test]
fn fresh_join_first_drag_reaches_edge_before_click_commit() {
    for (release, leave_edge) in [(false, false), (true, false), (false, true)] {
        let mut g = group();
        restart(&mut g, 1);
        let b = g[1].me();
        adjacent_screens(&mut g);
        for r in &mut g {
            r.cfg.settings.dnd = true;
            r.set_dnd_available(true);
        }
        pump(&mut g, false);
        let r = &mut g[1];
        let left = |pressed| InputEvent::Button {
            button: MouseButton::Left,
            pressed,
        };
        assert_eq!(physical(r, left(true), Some(Point::new(400., 300.))), Disposition::Pass);
        assert!(r.local_click_reserved());
        assert_eq!(motion(r, 999.), Disposition::Pass);
        assert_eq!(r.dnd_state_name(), "idle");
        if release {
            physical(r, left(false), None);
        }
        if leave_edge {
            physical(
                r,
                InputEvent::PointerDelta { dx: -200., dy: 0. },
                Some(Point::new(799., 300.)),
            );
        }
        pump(&mut g, false);
        assert_eq!(g[1].holder, b);
        assert_eq!(
            g[1].dnd_state_name(),
            if release || leave_edge { "idle" } else { "probing" }
        );
    }
}

#[test]
fn fresh_join_emergency_chord_and_long_escape_work_with_a_remote_keyboard_target() {
    for chord in [true, false] {
        let mut g = group();
        restart(&mut g, 1);
        let a = g[0].me();
        let r = &mut g[1];
        r.cfg.settings.emergency_hold_ms = 500;
        if chord {
            for code in [KeyCode::LEFT_CTRL, KeyCode::LEFT_ALT, KeyCode::LEFT_SHIFT] {
                physical(r, InputEvent::Key { code, pressed: true }, None);
            }
        }
        assert_independent(r, a);
        physical(
            r,
            InputEvent::Key {
                code: KeyCode::ESCAPE,
                pressed: true,
            },
            None,
        );
        if !chord {
            assert!(!r.paused());
            r.tick(500_010);
        }
        assert!(r.paused());
        assert_eq!(r.emergency(), Some(r.me()));
    }
}
