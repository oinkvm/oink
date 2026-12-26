//! Receiving Windows device, real router and hook entrance. No native input
//! is submitted. A downstream IME can replace an edge without acknowledging
//! either its own gesture state or Windows' eventual key state to Oink.
use super::*;
use oink_foundation::input::InjectEvent;

fn receiver(forward: bool) -> (Fixture, Arc<Mutex<Router>>) {
    let f = Fixture::new();
    f.forward.store(forward, Ordering::Relaxed);
    let mut b = router("unused");
    b.return_pointer_home();
    b.set_injected_key_observer(crate::capture_loop::observe_injected_key);
    b.drain_outputs();
    let b = Arc::new(Mutex::new(b));
    let handler = b.clone();
    let events = f.events.clone();
    with_state(|st| {
        st.mode = CaptureMode::Local;
        st.handler = Arc::new(move |event| {
            events.lock().unwrap().push(event.clone());
            handler.lock().unwrap().on_local_event(event, 1)
        });
    });
    (f, b)
}

fn receive(b: &Mutex<Router>, input: InputMsg) {
    assert!(b.lock().unwrap().input_message(PEER, Packet::Input(input), 1));
}

fn injections(b: &Mutex<Router>) -> Vec<(KeyCode, bool)> {
    b.lock()
        .unwrap()
        .drain_outputs()
        .into_iter()
        .filter_map(|o| match o {
            Output::Inject(InjectEvent::Key { code, pressed }) => Some((code, pressed)),
            Output::Send {
                msg: Packet::Input(InputMsg::Key { .. } | InputMsg::KeyRepeat { .. }),
                ..
            } => panic!("receiver reflected a key to the origin"),
            _ => None,
        })
        .collect()
}

fn tagged(vk: u32, scan: u32, extended: bool, pressed: bool, next_result: isize) {
    let info = KBDLLHOOKSTRUCT {
        vkCode: vk,
        scanCode: scan,
        flags: KBDLLHOOKSTRUCT_FLAGS(u32::from(extended) | LLKHF_INJECTED.0 | if pressed { 0 } else { 0x80 }),
        dwExtraInfo: INJECT_TAG,
        ..Default::default()
    };
    assert_eq!(
        keyboard_proc_with_next(
            0,
            WPARAM(if pressed { WM_KEYDOWN } else { WM_KEYUP } as usize),
            LPARAM((&info as *const KBDLLHOOKSTRUCT) as isize),
            || LRESULT(next_result)
        ),
        LRESULT(next_result)
    );
}

#[test]
fn receiver_ime_up_is_local_even_when_remote_win_ctrl_or_right_alt_is_held() {
    for forward in [false, true] {
        for (vk, scan, extended, code) in [
            (0x5b, 0x5b, true, KeyCode::LEFT_GUI),
            (0xa2, 0x1d, false, KeyCode::LEFT_CTRL),
            (0xa5, 0x38, true, KeyCode::RIGHT_ALT),
        ] {
            for (reject_down, replacement, reject_up) in [(1, true, 0), (0, true, 0), (0, false, 1)] {
                let (f, b) = receiver(forward);
                receive(&b, InputMsg::Key { code, pressed: true });
                assert_eq!(injections(&b), [(code, true)]);
                tagged(vk, scan, extended, true, reject_down);
                if replacement {
                    // With no local source, B must pass this UP even though
                    // the injection observer still reports A's contribution.
                    assert_eq!(deliver(vk, scan, extended, true, false), LRESULT(0));
                }
                assert!(crate::capture_loop::injected_key_held(code));
                assert!(physical_keys().is_empty());
                assert_eq!(with_state(|st| st.keys.len()), Some(0));
                focus_remote(&mut b.lock().unwrap(), 20);
                b.lock().unwrap().return_pointer_home();
                receive(
                    &b,
                    InputMsg::HeldSync {
                        keys: vec![code],
                        buttons: vec![],
                    },
                );
                receive(&b, InputMsg::KeyRepeat { code, n: 1 });
                receive(&b, InputMsg::Key { code, pressed: true });
                assert!(injections(&b).is_empty());
                receive(&b, InputMsg::Key { code, pressed: false });
                assert_eq!(injections(&b), [(code, false)]);
                tagged(vk, scan, extended, false, reject_up);
                assert!(!crate::capture_loop::injected_key_held(code));
                receive(
                    &b,
                    InputMsg::HeldSync {
                        keys: vec![code],
                        buttons: vec![],
                    },
                );
                receive(&b, InputMsg::Key { code, pressed: false });
                assert!(injections(&b).is_empty());
                assert!(f.events.lock().unwrap().is_empty());
            }
        }
    }
}

#[test]
fn same_ctrl_at_both_devices_releases_only_after_the_last_source_in_either_order() {
    let code = KeyCode::LEFT_CTRL;
    for forward in [false, true] {
        for peer_down_first in [false, true] {
            for peer_up_first in [false, true] {
                for replacement in [false, true] {
                    let (_f, b) = receiver(forward);
                    let peer_down = || {
                        receive(&b, InputMsg::Key { code, pressed: true });
                        assert_eq!(injections(&b), [(code, true)]);
                        tagged(0xa2, 0x1d, false, true, 0);
                    };
                    if peer_down_first {
                        peer_down();
                    }
                    // B's local key is native if pressed first, otherwise
                    // it joins A's already injected Ctrl.
                    assert_eq!(
                        deliver(0xa2, 0x1d, false, false, true),
                        LRESULT(isize::from(peer_down_first))
                    );
                    if !peer_down_first {
                        peer_down();
                    }
                    let peer_up = || receive(&b, InputMsg::Key { code, pressed: false });
                    let local_up = || {
                        assert_eq!(deliver(0xa2, 0x1d, false, replacement, false), LRESULT(1));
                        if replacement {
                            assert_eq!(deliver(0xa2, 0x1d, false, false, false), LRESULT(1));
                        }
                    };
                    if peer_up_first {
                        peer_up();
                    } else {
                        local_up();
                    }
                    assert!(injections(&b).is_empty());
                    assert!(crate::capture_loop::injected_key_held(code));
                    assert_eq!(physical_keys().contains(&code), peer_up_first);
                    if peer_up_first {
                        local_up();
                    } else {
                        peer_up();
                    }
                    assert_eq!(injections(&b), [(code, false)]);
                    tagged(0xa2, 0x1d, false, false, 0);
                    assert!(!crate::capture_loop::injected_key_held(code));
                    assert!(physical_keys().is_empty());
                }
            }
        }
    }
}

#[test]
fn a_tagged_press_does_not_replace_bs_own_outbound_software_press() {
    let (f, b) = receiver(true);
    let code = KeyCode::LEFT_CTRL;
    receive(&b, InputMsg::Key { code, pressed: true });
    assert_eq!(injections(&b), [(code, true)]);
    focus_remote(&mut b.lock().unwrap(), 20);
    b.lock().unwrap().drain_outputs();
    assert_eq!(deliver(0xa2, 0x1d, false, true, true), LRESULT(1));
    tagged(0xa2, 0x1d, false, true, 0);
    f.forward.store(false, Ordering::Relaxed);
    assert_eq!(deliver(0xa2, 0x1d, false, true, false), LRESULT(1));
    let edges: Vec<_> = b
        .lock()
        .unwrap()
        .drain_outputs()
        .into_iter()
        .filter_map(|o| match o {
            Output::Send {
                to: PEER,
                msg: Packet::Input(InputMsg::Key { code, pressed }),
                ..
            } => Some((code, pressed)),
            Output::Inject(InjectEvent::Key { .. }) => panic!("B released A's key"),
            _ => None,
        })
        .collect();
    assert_eq!(edges, [(code, true), (code, false)]);
    assert!(crate::capture_loop::injected_key_held(code));
    receive(&b, InputMsg::Key { code, pressed: false });
    assert_eq!(injections(&b), [(code, false)]);
}
