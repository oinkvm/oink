//! Windows promotes the primary touchscreen contact to legacy mouse input.
//! The signature is per message (including UP), independent of INJECTED and
//! of PTP activity. No timing window: an interleaved real mouse still routes.
use super::*;

/// MI_WP_SIGNATURE with the touch bit set. Low seven bits are a cursor ID,
/// not a contact count. Pen promotion clears bit 7. Oink injects PT_TOUCHPAD
/// (5), not PT_TOUCH (2); its own mouse tags/transition markers never match.
/// See Microsoft "System Events and Mouse Messages". A driver that presents
/// only an ordinary mouse cannot be identified here.
pub(crate) fn promoted(extra: usize) -> bool {
    (extra as u32 & 0xffff_ff80) == 0xff51_5780
}

pub(super) fn pass(msg: u32, info: &MSLLHOOKSTRUCT, next: impl FnOnce() -> LRESULT) -> LRESULT {
    let _in_hook = InHook::enter();
    // Like opted-out external motion, account before a downstream hook can
    // reenter. Never put touch buttons into the external or physical ledger.
    let movement =
        (msg == WM_MOUSEMOVE).then(|| super::super::warp::accepted_touch(cursor_pos_checked().ok(), info.pt));
    let down = matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN);
    if down || msg == WM_MOUSEMOVE {
        observe(info.pt, down, true);
    }
    let result = next();
    if result.0 != 0
        && let Some(movement) = movement
    {
        super::super::warp::rejected(movement);
    }
    result
}

// Invoke outside the State borrow. The router folds a promoted press into
// an existing proposal or an already acquired local focus.
pub(super) fn observe(pt: POINT, down: bool, promoted_mouse: bool) {
    if with_state(|st| {
        if !st.capture_enabled || !st.continuity.available() {
            return false;
        }
        if promoted_mouse {
            st.last_mouse_hook = Instant::now();
        }
        if st.drag_anchor.is_some() {
            return false;
        }
        if matches!(st.mode, CaptureMode::Remote { .. }) && !st.touch_uncovered {
            // A late cover ACK or game clip must not move the native contact
            // back to park while the group is checking for an active drag.
            st.touch_uncovered = true;
            st.raw_capture.update(false, st.park);
            st.park_marker = None;
            st.park_acceptance = None;
            st.park_commit.cancel();
            st.hider.uncover_touch();
        } else if st.mode == CaptureMode::Local && st.hider.owns_cover() {
            // A touch can arrive between native entry and its cover ACK.
            // Leave the contact to Windows instead of refreshing the shape.
            st.hider.uncover_touch();
        }
        true
    }) == Some(true)
    {
        crate::capture_loop::local_touch(to_point(pt), down);
    }
}
