//! Direct display touch only. WKWebView can synthesize a DOM mousedown, but
//! AppKit does not count a direct touch in NSEvent.pressedMouseButtons.
use std::{ffi::c_void, rc::Rc};

use objc2::rc::Retained;
use objc2_app_kit::{NSEvent, NSWindow, NSWindowStyleMask};
use tauri::WebviewWindow;

use super::{DragPhase, RESIZE_OVERHANG, SHADOW_GUTTER, TITLE_DRAG, TitleDrag};
use crate::shell::TitleTouchLayout;

unsafe extern "C" {
    fn oink_install_title_touch(
        web: *const c_void,
        hit: extern "C" fn(*const c_void, f64, f64, f64) -> bool,
        begin: extern "C" fn(*const c_void) -> u64,
        finish: extern "C" fn(*const c_void, u64, bool),
    );
}

pub(super) fn install(window: &WebviewWindow) -> tauri::Result<()> {
    window.with_webview(|view| {
        // SAFETY: AppKit lends the live WKWebView on its main thread. Swift
        // retains only the callbacks and a window identity, never a Rust borrow.
        unsafe { oink_install_title_touch(view.inner(), hit, begin, finish) };
    })
}

fn owner(window: *const c_void) -> Option<Rc<TitleDrag>> {
    TITLE_DRAG
        .with(|slot| slot.borrow().clone())
        .filter(|drag| Retained::as_ptr(&drag.native).cast::<c_void>() == window)
}

pub(crate) fn layout(window: &NSWindow, layout: Option<TitleTouchLayout>) {
    if let Some(drag) = owner(std::ptr::from_ref(window).cast()) {
        drag.touch_layout.replace(layout);
    }
}

pub(crate) fn hidden(window: &NSWindow) {
    if let Some(drag) = owner(std::ptr::from_ref(window).cast()) {
        drag.finish();
    }
}

fn blank(layout: &TitleTouchLayout, x: f64, y: f64, width: f64) -> bool {
    // Reject a stale WebView layout during a resize. Reserve the 16-point
    // corners, 4-point resize strip and native controls even before alignment.
    let inset = SHADOW_GUTTER + 12.0;
    (width - layout.width).abs() < 1.0
        && x > inset
        && x < width - inset
        && y > SHADOW_GUTTER + RESIZE_OVERHANG
        && y >= layout.top
        && y < layout.bottom
        && !layout.blocked.iter().any(|&[left, right]| x >= left && x <= right)
}

extern "C" fn hit(window: *const c_void, x: f64, y: f64, width: f64) -> bool {
    owner(window).is_some_and(|drag| {
        drag.native.alphaValue() > 0.0
            && NSEvent::pressedMouseButtons() & 1 == 0
            && drag
                .touch_layout
                .borrow()
                .as_ref()
                .is_some_and(|layout| blank(layout, x, y, width))
    })
}

extern "C" fn begin(window: *const c_void) -> u64 {
    let Some(drag) = owner(window) else { return 0 };
    if !drag.native.isVisible()
        || !drag.native.isKeyWindow()
        || drag.native.alphaValue() == 0.0
        || drag.native.styleMask().contains(NSWindowStyleMask::FullScreen)
        || NSEvent::pressedMouseButtons() & 1 != 0
        || drag.touch_layout.borrow().is_none()
    {
        return 0;
    }
    // As with a subsequent mouse-down, supersede a previous ordinary move.
    // WindowDragGesture itself owns the move. Never call Tao with a touch event.
    drag.begin(DragPhase::Touch)
}

fn on_finish(phase: DragPhase, current: u64, token: u64, released: bool) -> DragPhase {
    if phase != DragPhase::Touch || token != current {
        return phase;
    }
    if released { DragPhase::Moving } else { DragPhase::Idle }
}

extern "C" fn finish(window: *const c_void, token: u64, released: bool) {
    if let Some(drag) = owner(window) {
        let phase = drag.phase.get();
        let next = on_finish(phase, drag.generation.get(), token, released);
        if phase != next {
            // Successful releases retain the same tiling lease as mouse moves.
            // Cancellation has no pending tile and restores the mask immediately.
            if next == DragPhase::Idle {
                drag.finish();
            } else {
                drag.phase.set(next);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_current_blank_title_points_inside_the_resize_strips() {
        let layout = TitleTouchLayout {
            width: 1088.0,
            top: 24.0,
            bottom: 68.0,
            blocked: vec![[42.0, 110.0], [124.0, 152.0], [901.0, 1050.0]],
        };
        assert!(blank(&layout, 500.0, 45.0, 1088.0));
        for (x, y) in [
            (30.0, 40.0),
            (500.0, 28.0),
            (500.0, 68.0),
            (53.0, 44.0),
            (124.0, 44.0),
            (980.0, 44.0),
        ] {
            assert!(!blank(&layout, x, y, 1088.0));
        }
        assert!(!blank(&layout, 500.0, 45.0, 920.0));
    }

    #[test]
    fn cancellation_cannot_revoke_a_tile_later_drag_or_mouse_move() {
        use DragPhase::*;
        assert!(on_finish(Touch, 1, 1, false) == Idle);
        let released = on_finish(Touch, 1, 1, true);
        assert!(released == Moving);
        assert!(on_finish(released, 1, 1, false) == Moving);
        assert!(on_finish(Restoring(1), 1, 1, false) == Restoring(1));
        assert!(on_finish(Touch, 2, 1, false) == Touch);
        assert!(on_finish(Idle, 1, 1, true) == Idle);
    }
}
