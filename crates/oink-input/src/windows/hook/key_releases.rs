//! Dispatch observed UPs, retaining their order across native reentry.
use super::*;
use std::collections::VecDeque;
use windows::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::WindowsAndMessaging::{PostThreadMessageW, WM_KEYUP, WM_SYSKEYUP},
};

pub(super) const MESSAGE: u32 = WM_APP + 8;
struct Release {
    press: Option<local_releases::Press>,
    message: u32,
    info: KBDLLHOOKSTRUCT,
    instant: Instant,
    source_time: oink_foundation::input::CaptureTime,
}
thread_local! {
    static PENDING: RefCell<VecDeque<Release>> = const { RefCell::new(VecDeque::new()) };
}

impl Release {
    fn dispatch(self) -> bool {
        if self.press.is_some_and(|press| !press.still_current()) {
            return false;
        }
        let _source_time = crate::source_time::CaptureScope::new(self.source_time);
        // prepare_key retires the native press before calling the handler.
        // No callback can retire a newer generation on return.
        let prepared = with_state(|state| state.prepare_key(self.message, &self.info, self.instant));
        let available = prepared.is_some();
        finish(prepared);
        available
    }
}

pub(super) fn submit(message: u32, info: &KBDLLHOOKSTRUCT, press: Option<local_releases::Press>) {
    if !matches!(message, WM_KEYUP | WM_SYSKEYUP) || info.vkCode >= 256 || keyboard_scancode(info).is_none() {
        return;
    }
    let release = Release {
        press,
        message,
        info: *info,
        instant: Instant::now(),
        source_time: crate::source_time::capture_time(),
    };
    if crate::capture_loop::callback_available() && with_state(|_| ()).is_some() {
        release.dispatch();
        return;
    }
    // Native mode changes may pump LL callbacks while State or the owner
    // is borrowed. Preserve the observed UP and its generation, never replay
    // it into Windows. Both hardware and replacement releases use this FIFO.
    let mut queued = false;
    let wake = PENDING.with_borrow_mut(|pending| {
        // Bound duplicates by active generation. Neutral VK_CONTROL can
        // represent either side. Only untracked hardware needs the VK fallback.
        if pending.iter().any(|old| match (old.press, press) {
            (Some(a), Some(b)) => a.generation == b.generation,
            (None, None) => hold_vk(&old.info) == hold_vk(info),
            _ => false,
        }) {
            return false;
        }
        let wake = pending.is_empty();
        queued = true;
        pending.push_back(release);
        wake
    });
    keyboard_trace::release(keyboard_trace::Stage::Deferred, info, queued);
    if wake {
        #[cfg(all(test, debug_assertions))]
        if TEST_CURSOR.with(|cursor| cursor.get().is_some()) {
            // Recording fixtures explicitly drive the next safe callback/turn.
            return;
        }
        // SAFETY: post to this hook thread's existing message queue. No pointer
        // escapes; the retained native struct is copied into thread-local storage.
        if let Err(error) = unsafe { PostThreadMessageW(GetCurrentThreadId(), MESSAGE, WPARAM(0), LPARAM(0)) } {
            tracing::warn!(%error, "cannot wake deferred keyboard release; next callback will drain it");
        }
    }
}

pub(super) fn drain() {
    if !crate::capture_loop::callback_available() || with_state(|_| ()).is_none() {
        return;
    }
    while let Some(release) = PENDING.with_borrow_mut(VecDeque::pop_front) {
        let info = release.info;
        let available = release.dispatch();
        keyboard_trace::release(keyboard_trace::Stage::Drained, &info, available);
    }
}

pub(super) fn clear() {
    local_releases::clear();
    PENDING.with_borrow_mut(|pending| {
        for release in pending.iter() {
            keyboard_trace::release(keyboard_trace::Stage::QueueCleared, &release.info, true);
        }
        pending.clear();
    });
}
