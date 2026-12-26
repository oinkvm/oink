//! A same-volume move out of the root can convert a placeholder to a plain
//! file without a CF close (Windows 11, build56-copy-folder-move). Observe
//! namespace removals too. Never infer a deletion just from a watcher event.
use super::*;
use std::fs::File;
use std::os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

#[derive(Default)]
pub(super) struct Watch(Arc<Mutex<Option<Arc<File>>>>);
impl Watch {
    pub(super) fn start(&self, service: &Service) -> io::Result<()> {
        let file = Arc::new(
            std::fs::OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_OVERLAPPED | FILE_FLAG_BACKUP_SEMANTICS)
                .open(&service.root)?,
        );
        {
            let mut active = self.0.lock().unwrap();
            if service.stopping.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            *active = Some(file.clone());
        }
        let active = self.0.clone();
        let queue = service.queue.clone();
        // Arm before recovery to cover changes during the initial walk.
        let (ready, armed) = mpsc::channel();
        std::thread::Builder::new()
            .name("oink-cloud-directory".into())
            .spawn(move || {
                let mut ready = Some(ready);
                let mut buffer = vec![0_u32; 16384];
                loop {
                    let mut op = OVERLAPPED::default();
                    let guard = active.lock().unwrap();
                    if guard.is_none() {
                        break;
                    }
                    // SAFETY: one outstanding operation on a private directory handle.
                    // The DWORD-aligned buffer and op stay put until GetOverlappedResult
                    // completes, including when stop cancels this read.
                    let started = unsafe {
                        ReadDirectoryChangesW(
                            file.as_raw_handle(),
                            buffer.as_mut_ptr().cast(),
                            std::mem::size_of_val(buffer.as_slice()) as u32,
                            1,
                            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                            std::ptr::null_mut(),
                            &mut op,
                            None,
                        )
                    };
                    if started == 0 {
                        let error = io::Error::last_os_error();
                        if let Some(tx) = ready.take() {
                            let _ = tx.send(Err(error));
                        } else {
                            tracing::warn!(%error,"received directory watch ended");
                            queue.retry(|work| work.rewatch = true);
                        }
                        break;
                    }
                    drop(guard);
                    if let Some(tx) = ready.take() {
                        let _ = tx.send(Ok(()));
                    }
                    let mut count = 0;
                    // SAFETY: same private handle, live op, and a valid byte-count output.
                    if unsafe { GetOverlappedResult(file.as_raw_handle(), &op, &mut count, 1) } == 0 {
                        let error = io::Error::last_os_error();
                        if error.raw_os_error() == Some(ERROR_OPERATION_ABORTED as i32) {
                            break;
                        }
                        tracing::warn!(%error,"received directory notifications interrupted");
                        if error.raw_os_error() != Some(ERROR_NOTIFY_ENUM_DIR as i32) {
                            queue.retry(|work| work.rewatch = true);
                            break;
                        }
                        queue.change(|work| work.full = true);
                        continue;
                    }
                    // SAFETY: initialized DWORD buffer, truncated to returned byte count.
                    let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), count as usize) };
                    match changed_paths(bytes) {
                        None => queue.change(|work| work.full = true),
                        Some(paths) if !paths.is_empty() => {
                            tracing::debug!(count = paths.len(), "received directory changes observed");
                            queue.change(|work| work.paths.extend(paths));
                        }
                        _ => {}
                    }
                }
            })?;
        armed.recv().map_err(io::Error::other)?
    }
    pub(super) fn stop(&self) {
        if let Some(file) = self.0.lock().unwrap().take() {
            // SAFETY: serialized with arming. The worker drains any pending read.
            unsafe {
                CancelIoEx(file.as_raw_handle(), std::ptr::null());
            }
        }
    }
}

// FILE_NOTIFY_INFORMATION. A zero-byte completion means buffer overflow.
// Paired in-root renames are handled by CF's identity-aware completion. An
// unpaired old name is also possible at a subtree boundary.
fn changed_paths(mut bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let mut old = None;
    loop {
        let word = |start: usize| Some(u32::from_le_bytes(bytes.get(start..start + 4)?.try_into().ok()?));
        let next = word(0)? as usize;
        let action = word(4)?;
        let len = word(8)? as usize;
        let name = bytes.get(12..12 + len)?;
        if action != FILE_ACTION_RENAMED_NEW_NAME {
            paths.extend(old.take());
        }
        if matches!(
            action,
            FILE_ACTION_REMOVED | FILE_ACTION_RENAMED_OLD_NAME | FILE_ACTION_RENAMED_NEW_NAME
        ) {
            let wide: Vec<_> = name.as_chunks::<2>().0.iter().map(|w| u16::from_le_bytes(*w)).collect();
            let path = PathBuf::from(std::ffi::OsString::from_wide(&wide));
            if action == FILE_ACTION_RENAMED_OLD_NAME {
                old = Some(path);
            } else {
                old = None;
                paths.push(path);
            }
        }
        if next == 0 {
            paths.extend(old);
            return Some(paths);
        }
        bytes = bytes.get(next..)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn change(action: u32, name: u16, next: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        for word in [next, action, 2] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend(name.to_le_bytes());
        bytes.extend([0, 0]);
        bytes
    }
    #[test]
    fn changes_distinguish_root_exit_from_internal_rename_and_overflow() {
        assert!(changed_paths(&[]).is_none());
        let mut bytes = change(FILE_ACTION_RENAMED_OLD_NAME, 97, 16);
        bytes.extend(change(FILE_ACTION_RENAMED_NEW_NAME, 98, 16));
        bytes.extend(change(FILE_ACTION_REMOVED, 99, 0));
        assert_eq!(changed_paths(&bytes).unwrap(), [PathBuf::from("b"), PathBuf::from("c")]);
        assert_eq!(
            changed_paths(&change(FILE_ACTION_RENAMED_OLD_NAME, 97, 0)).unwrap(),
            [PathBuf::from("a")]
        );
    }
}
