//! The macOS computer name and its change notification.
use std::ffi::{CStr, c_char};
use std::sync::OnceLock;
use tokio::sync::watch;

unsafe extern "C" {
    fn oink_computer_name(out: *mut c_char, capacity: usize) -> bool;
    fn oink_watch_computer_name() -> bool;
}

static CHANGES: OnceLock<Option<watch::Sender<()>>> = OnceLock::new();

pub(crate) fn current() -> Option<String> {
    let mut buffer: [c_char; 1024] = [0; 1024];
    // SAFETY: the bridge writes at most `capacity` bytes, including the NUL.
    if !unsafe { oink_computer_name(buffer.as_mut_ptr(), buffer.len()) } {
        return None;
    }
    // SAFETY: a successful call leaves a NUL-terminated string in the live buffer.
    let name = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    name.to_str().ok().map(str::to_owned)
}

/// Observe later changes; `None` when the system refuses the notification.
pub(crate) fn subscribe() -> Option<watch::Receiver<()>> {
    CHANGES
        .get_or_init(|| {
            // SAFETY: registers one process-lifetime notification. Its callback
            // reads this cell without waiting for the initialization to finish.
            unsafe { oink_watch_computer_name() }.then(|| watch::channel(()).0)
        })
        .as_ref()
        .map(watch::Sender::subscribe)
}

#[unsafe(no_mangle)]
extern "C" fn oink_computer_name_changed() {
    if let Some(Some(changes)) = CHANGES.get() {
        changes.send_replace(());
    }
}

#[cfg(test)]
#[test]
fn the_computer_name_is_readable_and_observable() {
    assert!(current().is_some_and(|name| !name.is_empty()));
    assert!(subscribe().is_some());
}
