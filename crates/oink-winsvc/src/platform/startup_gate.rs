//! Live version-switch admission, independent of the OinkInput service.
use super::{Handle, check, security, wide};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{Foundation::*, Storage::FileSystem::*, System::IO::OVERLAPPED};

mod msi;
pub use msi::BootRecovery;
pub const BOOT_RECOVERY_RUNNING: &str = "oink_msi_recovery_running";
pub const BOOT_RECOVERY_REMOVED: &str = "oink_msi_recovery_removed";

fn signal_path() -> io::Result<PathBuf> {
    Ok(security::install_dir()?.join("maintenance").join("startup-switching"))
}

/// Acquire only while the worker owns the exclusive maintenance lock, before
/// draining processes. Close before reopening the installed UI or waiting for reboot.
pub fn block() -> io::Result<File> {
    hold(&signal_path()?)
}

fn hold(path: &Path) -> io::Result<File> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    // Check the maintenance and Oink ACLs. Replacing Oink would also replace
    // the checking service, so only redirection matters above that boundary.
    security::check_product_entry(directory, true, security::acl_safe)?;
    let descriptor = security::descriptor("O:SYG:SYD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;BU)")?;
    let attrs = descriptor.attrs();
    let name = wide(path.to_str().ok_or(io::ErrorKind::InvalidInput)?);
    let create = || {
        // SAFETY: fixed child of the existing protected maintenance directory.
        Handle::new(unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE | DELETE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attrs,
                CREATE_NEW,
                FILE_FLAG_DELETE_ON_CLOSE,
                ptr::null_mut(),
            )
        })
    };
    let handle = match create() {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            // A power cut can leave the directory entry without the range
            // lock. The caller owns maintenance.lock, so no live worker can
            // own the old signal. Recreate it with the intended reader ACL.
            let stale = open_signal(path)?;
            validate_signal(&stale)?;
            std::fs::remove_file(path)?;
            drop(stale);
            create()?
        }
        result => result?,
    };
    // SAFETY: transfer the sole handle into File.
    let file = unsafe { File::from_raw_handle(handle.0) };
    std::mem::forget(handle);
    (&file).write_all(&[0])?;
    lock(&file)?;
    Ok(file)
}

fn lock(file: &File) -> io::Result<()> {
    let mut range = OVERLAPPED::default();
    // SAFETY: valid file, lock one byte at the zero offset in the initialized record.
    check(unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut range,
        )
    })
}

/// A successful open or a leftover file is not evidence. Windows refuses a
/// ReadFile across another handle's exclusive range with ERROR_LOCK_VIOLATION.
/// Readers share read/write/delete and never retain or acquire the worker's
/// lock. The worker handle deletes the signal on close, including on a crash.
/// The readers include FILE_SHARE_DELETE so Windows can open the delete-on-close file.
pub fn switching() -> io::Result<bool> {
    let path = signal_path()?;
    if !switching_at(&path, validate_signal)? {
        return Ok(false);
    }
    // The file at the launch path can be renamed by MSI between process
    // creation and this check. Identify the running UI by its loader path.
    installed_ui()
}

/// Observe the authenticated outer MSI holder, including upgrades driven by
/// released workers that predate the file gate.
pub fn msi_switching() -> io::Result<bool> {
    if !installed_ui()? {
        return Ok(false);
    }
    msi::active()
}

/// The protected MSI boot runner has validated its capsule and is recovering.
pub fn boot_recovery() -> io::Result<Option<BootRecovery>> {
    msi::boot_recovery()
}

fn installed_ui() -> io::Result<bool> {
    let exe = std::env::current_exe()?;
    Ok(exe
        .as_os_str()
        .eq_ignore_ascii_case(security::install_dir()?.join("oink.exe").as_os_str()))
}

fn switching_at(path: &Path, validate: impl FnOnce(&File) -> io::Result<()>) -> io::Result<bool> {
    let mut file = match open_signal(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    match file.read(&mut [0]) {
        Ok(_) => Ok(false),
        Err(error) if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) => {
            validate(&file)?;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

fn open_signal(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

fn validate_signal(file: &File) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the open file remains pinned while checking its identity.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    if info.nNumberOfLinks != 1
        || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0
    {
        return Err(super::denied());
    }
    security::acl_safe_handle(file.as_raw_handle())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_held_range_blocks_startup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("guard");
        let probe = || switching_at(&path, |_| Ok(())).unwrap();
        assert!(!probe());
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        (&file).write_all(&[0]).unwrap();
        assert!(!probe());
        lock(&file).unwrap();
        assert!(probe());
        assert!(probe());
        drop(file);
        assert!(!probe());
    }
}
