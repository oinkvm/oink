//! Drive only the hook callback and a fake downstream hook. A second finger
//! isn't promoted by Windows; these tests cover the observable primary stream.
use super::*;

const TOUCH: usize = 0xff51_5780;
const PEN: usize = 0xff51_5700;

fn send(msg: u32, pt: POINT, extra: usize, flags: u32, result: isize) -> isize {
    let info = MSLLHOOKSTRUCT {
        pt,
        dwExtraInfo: extra,
        flags,
        mouseData: 120 << 16,
        ..Default::default()
    };
    mouse_proc_with_next(
        0,
        WPARAM(msg as usize),
        LPARAM((&info as *const MSLLHOOKSTRUCT) as isize),
        || LRESULT(result),
    )
    .0
}

#[test]
fn promoted_touch_tap_swipe_hold_and_multiple_contacts_leave_native_sequence_intact() {
    let f = Fixture::new();
    let pt = POINT { x: -8, y: 42 };
    for forward in [false, true] {
        f.forward.store(forward, Ordering::Relaxed);
        for flags in [0, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED] {
            f.touches.lock().unwrap().clear();
            for msg in [
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_LBUTTONDOWN,
                WM_MOUSEMOVE,
                WM_MOUSEMOVE,
                WM_LBUTTONUP,
                WM_RBUTTONDOWN,
                WM_RBUTTONUP,
                // A two-finger gesture may yield wheel messages, not a second press.
                WM_MOUSEWHEEL,
                WM_MOUSEHWHEEL,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
            ] {
                assert_eq!(
                    send(msg, pt, TOUCH | 17, flags, 37),
                    37,
                    "must return downstream result"
                );
            }
            assert!(f.events.lock().unwrap().is_empty());
            assert_eq!(
                *f.touches.lock().unwrap(),
                [true, true, false, false, true, true].map(|down| (to_point(pt), down))
            );
            assert_eq!(cursor_pos(), POINT { x: 1920, y: 1080 });
        }
    }
}

#[test]
fn touch_does_not_claim_pen_mouse_ptp_or_oink_events() {
    let f = Fixture::new();
    let pt = cursor_pos();
    f.forward.store(true, Ordering::Relaxed);
    for id in 0..=127 {
        assert!(touch::promoted(TOUCH | id));
        assert!(!touch::promoted(PEN | id));
    }
    for extra in [0, 0x80, 0xff50_5780, PEN | 127] {
        assert_eq!(send(WM_LBUTTONDOWN, pt, extra, 0, 0), 1);
        assert_eq!(send(WM_LBUTTONUP, pt, extra, 0, 0), 1);
    }
    // PTP data uses digitizer usage 05 and unmarked mouse promotion.
    with_state(|s| s.raw.last_touch = Some(Instant::now()));
    assert_eq!(send(WM_LBUTTONDOWN, pt, 0, 0, 0), 1);
    assert_eq!(f.events.lock().unwrap().last().unwrap().source, SourceKind::Touchpad);
    assert_eq!(send(WM_LBUTTONUP, pt, 0, 0, 0), 1);
    for tag in [INJECT_TAG, inject::SHAPE_REFRESH_TAG] {
        assert_eq!(send(WM_LBUTTONDOWN, pt, tag, LLMHF_INJECTED, 0), 0);
    }
    assert!(!touch::promoted(TRANSITION_TAG));
    assert!(f.touches.lock().unwrap().is_empty());
    // PTP activity cannot override a positive touch signature.
    assert_eq!(send(WM_LBUTTONDOWN, pt, TOUCH, 0, 0), 0);
    assert_eq!(send(WM_LBUTTONUP, pt, TOUCH, 0, 0), 0);
    assert_eq!(*f.touches.lock().unwrap(), [(to_point(pt), true)]);
}

#[test]
fn first_mouse_after_touch_uses_new_position_even_with_old_park_readback() {
    let f = Fixture::new();
    let pt = POINT { x: 80, y: 55 };
    with_state(|st| st.relative_requested = true);
    assert_eq!(send(WM_MOUSEMOVE, pt, TOUCH, LLMHF_INJECTED, 0), 0);
    assert_eq!(send(WM_LBUTTONDOWN, pt, TOUCH, 0, 0), 0);
    assert_eq!(send(WM_LBUTTONUP, pt, TOUCH, LLMHF_INJECTED, 0), 0);
    assert_eq!(with_state(|st| st.wants_raw_capture()), Some(false));
    with_state(|st| st.relative_requested = false);
    assert_eq!(send(WM_MOUSEMOVE, POINT { x: 83, y: 53 }, 0, 0, 0), 1);
    let events = f.events.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, InputEvent::PointerDelta { dx: 3., dy: -2. });
}

#[test]
fn touch_retires_pending_park_before_delayed_cover_completion() {
    use crate::windows::cursor::test_native as native;
    let pt = POINT { x: 120, y: 100 };
    let _native = native::Guard::at(pt);
    let f = Fixture::new();
    let marker = with_state(|st| {
        st.hider = native::hider();
        st.execute(Transition::Remote(st.park), Via::InHook);
        native::set_showing(false);
        st.cover_acknowledged(1).unwrap()
    })
    .unwrap();
    assert_eq!(send(WM_LBUTTONDOWN, pt, TOUCH, 0, 0), 0);
    with_state(|st| {
        assert!(!st.hider.is_hidden());
        assert!(matches!(
            st.prepare_marker(marker.target, marker.extra),
            Prepared::Swallow
        ));
        st.finish_park_input(marker.extra, true);
        assert!(!st.hider.park_pending());
    });
    assert_eq!(send(WM_LBUTTONUP, pt, TOUCH, 0, 0), 0);
    assert!(native::moves().is_empty());
    assert!(f.events.lock().unwrap().is_empty());
}

#[test]
fn two_finger_scroll_does_not_steal_a_concurrent_real_mouse_release() {
    let f = Fixture::new();
    let pt = cursor_pos();
    // Only the primary finger generates the mouse button. Companion gesture
    // wheels, even with another cursor ID, are also exclusively local.
    assert_eq!(send(WM_LBUTTONDOWN, pt, 0, 0, 0), 1);
    for (msg, id) in [
        (WM_LBUTTONDOWN, 1),
        (WM_MOUSEWHEEL, 2),
        (WM_MOUSEHWHEEL, 2),
        (WM_LBUTTONUP, 1),
    ] {
        assert_eq!(send(msg, pt, TOUCH | id, 0, 0), 0);
    }
    assert_eq!(send(WM_LBUTTONUP, pt, 0, 0, 0), 1);
    let events = f.events.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.physical && e.source == SourceKind::Mouse));
    assert_eq!(*f.touches.lock().unwrap(), [(to_point(pt), true)]);
}

#[test]
fn mouse_can_revisit_pre_touch_pixel_without_a_swallowed_move() {
    let f = Fixture::new();
    f.forward.store(true, Ordering::Relaxed);
    with_state(|st| {
        st.mode = CaptureMode::Local;
        st.handler = Arc::new(|_| Disposition::Pass);
    });
    let old = POINT { x: 238, y: 246 };
    let hit = POINT { x: 143, y: 176 };
    for flags in [0, LLMHF_INJECTED] {
        TEST_CURSOR.with(|c| c.set(Some(old)));
        assert_eq!(send(WM_MOUSEMOVE, hit, TOUCH, LLMHF_INJECTED, 0), 0);
        TEST_CURSOR.with(|c| c.set(Some(hit)));
        assert_eq!(send(WM_LBUTTONDOWN, hit, TOUCH, LLMHF_INJECTED, 0), 0);
        assert_eq!(send(WM_LBUTTONUP, hit, TOUCH, LLMHF_INJECTED, 0), 0);
        assert_eq!(send(WM_MOUSEMOVE, old, 0, flags, 0), 0);
    }
}

#[test]
fn raw_only_contact_can_recall_without_any_mouse_promotion() {
    let f = Fixture::new();
    let start = POINT { x: 143, y: 176 };
    let end = POINT { x: 107, y: 176 };
    touch::observe(start, true, false);
    touch::observe(end, false, false);
    assert_eq!(
        *f.touches.lock().unwrap(),
        [(to_point(start), true), (to_point(end), false)]
    );
    assert!(f.events.lock().unwrap().is_empty());
    assert_eq!(with_state(|st| st.raw.last_touch), Some(None));
    assert_eq!(cursor_pos(), POINT { x: 1920, y: 1080 });
}
