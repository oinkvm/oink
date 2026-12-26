//! Recorder-owned paths only. Never put an absolute path or an opaque I/O message
//! into status or ordinary logs.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

pub(super) const ROOT: &str = "Logs/Diagnostics";
pub(super) const BUFFER: &str = "Logs/Diagnostics/buffer";
pub(super) const DOMAIN: &str = "Logs/Diagnostics/domain";
pub(super) const RUNNING: &str = "Logs/Diagnostics/running";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{operation} {location}: {reason} (os error {code:?})")]
pub struct RecorderIssue {
    pub operation: String,
    pub location: String,
    pub reason: String,
    pub code: Option<i32>,
}

impl RecorderIssue {
    pub(super) fn new(operation: &str, location: &str, error: &io::Error) -> Self {
        let reason = match error.kind() {
            #[cfg(windows)]
            _ if error.raw_os_error() == Some(19) => "readonly",
            #[cfg(windows)]
            _ if matches!(error.raw_os_error(), Some(39 | 112)) => "full",
            io::ErrorKind::PermissionDenied => "permission",
            io::ErrorKind::ReadOnlyFilesystem => "readonly",
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "full",
            io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory | io::ErrorKind::AlreadyExists => "conflict",
            io::ErrorKind::Unsupported if operation == "directory link" => "link",
            _ => "io",
        };
        Self {
            operation: operation.into(),
            location: location.into(),
            reason: reason.into(),
            code: error.raw_os_error(),
        }
    }

    pub(super) fn report(error: &anyhow::Error) -> Self {
        let issue = error
            .downcast_ref::<Self>()
            .cloned()
            .unwrap_or_else(|| Self::new("initialize", ROOT, &io::Error::other("unclassified")));
        tracing::warn!(operation = %issue.operation, path = %issue.location, reason = %issue.reason,
            os_error = ?issue.code, "diagnostic recorder unavailable");
        issue
    }
}

pub(super) trait At<T> {
    fn at(self, operation: &str, location: &str) -> anyhow::Result<T>;
}
impl<T> At<T> for io::Result<T> {
    fn at(self, operation: &str, location: &str) -> anyhow::Result<T> {
        self.map_err(|error| {
            let issue = RecorderIssue::new(operation, location, &error);
            anyhow::Error::new(error).context(issue)
        })
    }
}

// Unlike preserve_invalid, keep every backup, including symlinks. An existence
// check followed by std::fs::rename could replace another preserved entry.
#[cfg(target_os = "macos")]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both nul-terminated strings are live for this synchronous call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both UTF-16 paths are nul terminated and live through MoveFileW.
    if unsafe { MoveFileW(from.as_ptr(), to.as_ptr()) } != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both nul-terminated strings are live for this synchronous call.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn move_new(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn broken_link(error: &io::Error) -> bool {
    #[cfg(unix)]
    let cycle = error.raw_os_error() == Some(libc::ELOOP);
    #[cfg(windows)]
    let cycle = error.raw_os_error() == Some(1921); // ERROR_CANT_RESOLVE_FILENAME
    cycle || matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
}

pub(super) fn private_dir(path: &Path, location: &str) -> anyhow::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && !meta.is_symlink() => return protect(path, location),
        Ok(meta) => {
            if meta.is_symlink() {
                // Only classify the target. A working directory link is left
                // intact: never chmod, rotate or write through it.
                match fs::metadata(path) {
                    Ok(target) if target.is_dir() => {
                        return Err(io::Error::from(io::ErrorKind::Unsupported)).at("directory link", location);
                    }
                    Ok(_) => {}
                    Err(e) if broken_link(&e) => {}
                    Err(e) => return Err(e).at("inspect link", location),
                }
            }
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let name = if location == ROOT { "Diagnostics" } else { "buffer" };
            let backup = path.with_file_name(format!("{name}.invalid-{stamp}"));
            move_new(path, &backup).at("preserve", location)?;
            tracing::warn!(path = location, backup = %format_args!("{location}.invalid-{stamp}"),
                cause = "expected directory", "preserved damaged local state");
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).at("inspect", location),
    }
    if location == ROOT
        && let Some(parent) = path.parent()
    {
        fs::create_dir_all(parent).at("create directory", "Logs")?;
    }
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    #[cfg(unix)]
    let created = fs::DirBuilder::new().mode(0o700).create(path);
    #[cfg(windows)]
    let created = fs::create_dir(path);
    created.at("create directory", location)
}

#[cfg(unix)]
fn protect(path: &Path, location: &str) -> anyhow::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .at("open directory", location)?;
    directory
        .set_permissions(fs::Permissions::from_mode(0o700))
        .at("set permissions", location)
}

#[cfg(windows)]
fn protect(_path: &Path, _location: &str) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exclusive_move_keeps_both_files_on_collision() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("buffer");
        let to = dir.path().join("buffer.invalid-1");
        fs::write(&from, b"new").unwrap();
        fs::write(&to, b"old").unwrap();
        assert!(move_new(&from, &to).is_err());
        assert_eq!(fs::read(from).unwrap(), b"new");
        assert_eq!(fs::read(to).unwrap(), b"old");
    }
}
