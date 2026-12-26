//! Only a monotonic timestamp. Never retain key codes, button numbers or positions.
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

// Unlock notifications can precede the next authoritative poll. They can only
// invalidate a ticket, never authorize a lock or unlock.
static SESSION: AtomicU64 = AtomicU64::new(0);

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn session_changed() {
    SESSION.fetch_add(1, Ordering::Release);
}
pub fn generation() -> u64 {
    SESSION.load(Ordering::Acquire)
}

static LAST: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
fn millis() -> u64 {
    // SAFETY: monotonic system tick counter, including suspend.
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}
#[cfg(target_os = "macos")]
fn millis() -> u64 {
    unsafe extern "C" {
        fn clock_gettime_nsec_np(clock_id: libc::clockid_t) -> u64;
    }
    // SAFETY: read-only continuous clock, including time the lid was closed.
    unsafe { clock_gettime_nsec_np(libc::CLOCK_MONOTONIC_RAW) / 1_000_000 }
}
#[cfg(not(any(windows, target_os = "macos")))]
fn millis() -> u64 {
    0
}

/// Successful Oink key/button down. Password jobs and display keepalives never call this.
pub fn injected_down() {
    LAST.fetch_max(millis(), Ordering::Relaxed);
}

#[cfg(windows)]
pub(crate) fn physical_down(event_ms: u32) {
    // GetLastInputInfo includes motion and scrolling. Use the existing hooks'
    // event times instead, unwrapping the 32-bit timestamp close to receipt.
    let now = millis();
    LAST.fetch_max(
        now.saturating_sub(u64::from((now as u32).wrapping_sub(event_ms))),
        Ordering::Relaxed,
    );
}

pub fn age() -> Option<Duration> {
    let t = LAST.load(Ordering::Relaxed);
    let age = (t != 0).then(|| Duration::from_millis(millis().saturating_sub(t)));
    #[cfg(target_os = "macos")]
    {
        #[link(name = "CoreGraphics", kind = "framework")]
        unsafe extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(state: i32, kind: u32) -> f64;
        }
        // HID system state also covers keys hidden from a session tap by Secure
        // Input. KeyDown, FlagsChanged and left/right/other mouse DOWN only.
        [10, 12, 1, 3, 25]
            .into_iter()
            .filter_map(|kind| {
                // SAFETY: read-only age query, no event contents.
                Duration::try_from_secs_f64(unsafe { CGEventSourceSecondsSinceLastEventType(1, kind) }).ok()
            })
            .chain(age)
            .min()
    }
    #[cfg(not(target_os = "macos"))]
    age
}

pub fn lid_closed() -> bool {
    #[cfg(target_os = "macos")]
    {
        crate::macos::lid_closed()
    }
    #[cfg(windows)]
    {
        crate::display_power::lid_closed()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}
