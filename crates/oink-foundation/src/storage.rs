//! Atomic local persistence. Private files are inaccessible to other ordinary
//! users from the first instant of creation, including the staging file.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Preserve the damaged contents of a rebuildable store before publishing its
/// replacement. The caller must own writes to the store.
pub fn preserve_invalid(path: &Path, cause: &impl std::fmt::Display) -> io::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let prefix = format!("{name}.invalid-");
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup = path.with_file_name(format!("{prefix}{timestamp}"));
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    std::fs::rename(path, &backup)?;
    tracing::warn!(path = %path.display(), backup = %backup.display(), %cause, "preserved damaged local state");
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let prune = || -> io::Result<()> {
        for entry in std::fs::read_dir(parent)? {
            let entry = entry?;
            if entry.path() != backup
                && entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix(&prefix))
                    .is_some_and(|suffix| suffix.parse::<u128>().is_ok())
                && entry.file_type()?.is_file()
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    };
    if let Err(error) = prune() {
        tracing::warn!(%error, path = %path.display(), "could not prune previous damaged local state");
    }
    Ok(())
}

#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod windows_retry;

/// Create a new owner-only file. Existing paths are never opened or truncated.
pub fn create_private_new(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        windows::create_private_new(path)
    }
    #[cfg(not(windows))]
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)
    }
}

/// Open a persistent Windows ownership lock with a user-only DACL and Medium
/// minimum integrity. Keep the file in place: unlinking would split ownership.
#[cfg(windows)]
pub fn open_private_lock(path: &Path) -> io::Result<File> {
    windows::open_private_lock(path)
}

/// Flush a private sibling, replace the destination atomically, and flush the
/// containing directory on Unix. Failed writes remove only their own staging file.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_impl(path, bytes, true)
}

/// Same private atomic publication, with retry diagnostics owned by the caller.
/// Used by the IPC publication supervisor to log one failure and one recovery.
pub fn atomic_write_quiet(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_impl(path, bytes, false)
}

fn atomic_write_impl(path: &Path, bytes: &[u8], _log_retries: bool) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let (temporary, mut file) = loop {
        let mut name = name.to_os_string();
        name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = parent.join(name);
        match create_private_new(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        #[cfg(windows)]
        windows::replace(&file, path, _log_retries)?;
        #[cfg(not(windows))]
        {
            drop(file);
            std::fs::rename(&temporary, path)?;
        }
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    #[cfg(windows)]
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_preserves_an_open_readers_snapshot() {
        use std::io::Read;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("journal.cbor");
        atomic_write(&path, b"before").unwrap();
        let mut reader = File::open(&path).unwrap();
        atomic_write(&path, b"after").unwrap();
        let mut previous = Vec::new();
        reader.read_to_end(&mut previous).unwrap();
        assert_eq!(previous, b"before");
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    }
    #[test]
    fn replace_and_failed_replace_leave_no_temporary_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        assert!(atomic_write(&folder, b"fail").is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
        assert!(create_private_new(&path).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
