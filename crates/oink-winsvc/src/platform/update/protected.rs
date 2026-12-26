use super::super::{Handle, check, denied, security, token, wide};
use oink_update::{Error, feed::hex};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::Win32::{
    Foundation::*,
    Security::Authorization::*,
    Security::*,
    Storage::FileSystem::*,
    System::Threading::*,
    System::WindowsProgramming::{FILE_RENAME_FLAG_POSIX_SEMANTICS, FILE_RENAME_FLAG_REPLACE_IF_EXISTS},
};

pub(super) fn system() -> io::Result<()> {
    // SAFETY: the pseudo handle refers to this process, and token() owns its token handle.
    let sid = security::sid_bytes(token(unsafe { GetCurrentProcess() })?.0)?;
    // SAFETY: SID bytes came from a validated Windows token.
    if unsafe { IsWellKnownSid(sid.as_ptr().cast_mut().cast(), WinLocalSystemSid) } == 0 {
        return Err(denied());
    }
    Ok(())
}
pub(in crate::platform) fn root() -> io::Result<PathBuf> {
    // Use the OS known folder, never ProgramFiles from a caller's environment.
    let parent = security::install_dir()?.parent().ok_or_else(denied)?.to_owned();
    Ok(parent.join("Oink"))
}
pub(super) fn maintenance() -> io::Result<PathBuf> {
    Ok(root()?.join("maintenance"))
}
fn acl(handle: HANDLE) -> io::Result<()> {
    let (mut owner, mut dacl, mut descriptor) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    // SAFETY: opened handle has READ_CONTROL; Windows allocates descriptor and returns interior pointers.
    unsafe {
        let code = GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let result = acl_policy(owner, dacl);
        if result.is_err() {
            let mut path = [0u16; 32768];
            let length = GetFinalPathNameByHandleW(handle, path.as_mut_ptr(), path.len() as u32, 0) as usize;
            let mut sddl = ptr::null_mut();
            if ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                1,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut sddl,
                ptr::null_mut(),
            ) != 0
            {
                let mut size = 0;
                while *sddl.add(size) != 0 {
                    size += 1;
                }
                tracing::error!(path = %String::from_utf16_lossy(&path[..length.min(path.len())]),
                    owner_dacl = %String::from_utf16_lossy(std::slice::from_raw_parts(sddl, size)), "unsafe maintenance ACL/owner");
                LocalFree(sddl.cast());
            }
        }
        LocalFree(descriptor);
        result
    }
}
// Pointers originate only from Windows-parsed security descriptors and remain
// live through this call. The policy can be exercised without creating a tree.
fn acl_policy(owner: windows_sys::Win32::Security::PSID, dacl: *mut ACL) -> io::Result<()> {
    // SAFETY: caller retains the OS-validated descriptor containing both pointers.
    unsafe {
        if owner.is_null() || dacl.is_null() || !security::privileged_sid(owner) {
            return Err(denied());
        }
        for index in 0..u32::from((*dacl).AceCount) {
            let mut entry = ptr::null_mut();
            check(GetAce(dacl, index, &mut entry))?;
            let header = &*entry.cast::<ACE_HEADER>();
            if header.AceFlags & INHERIT_ONLY_ACE as u8 != 0 {
                continue;
            }
            let sid = match header.AceType {
                0 | 9 => ptr::addr_of!((*entry.cast::<ACCESS_ALLOWED_ACE>()).SidStart)
                    .cast_mut()
                    .cast(),
                5 | 11 => {
                    let flags = ptr::addr_of!((*entry.cast::<ACCESS_ALLOWED_OBJECT_ACE>()).Flags).read();
                    let mut offset = std::mem::offset_of!(ACCESS_ALLOWED_OBJECT_ACE, ObjectType);
                    if flags & ACE_OBJECT_TYPE_PRESENT != 0 {
                        offset += size_of::<windows_sys::core::GUID>();
                    }
                    if flags & ACE_INHERITED_OBJECT_TYPE_PRESENT != 0 {
                        offset += size_of::<windows_sys::core::GUID>();
                    }
                    entry.cast::<u8>().add(offset).cast()
                }
                _ => continue, // Deny/audit ACEs do not grant writes.
            };
            {
                let allowed = &*entry.cast::<ACCESS_ALLOWED_ACE>();
                let write = GENERIC_ALL
                    | GENERIC_WRITE
                    | DELETE
                    | WRITE_DAC
                    | WRITE_OWNER
                    | FILE_WRITE_DATA
                    | FILE_APPEND_DATA
                    | FILE_WRITE_EA
                    | FILE_WRITE_ATTRIBUTES
                    | FILE_DELETE_CHILD;
                if allowed.Mask & write != 0 && !security::privileged_sid(sid) {
                    return Err(denied());
                }
            }
        }
        Ok(())
    }
}
pub(super) fn inspect(file: &File, directory: bool) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: owned file handle and correctly sized writable metadata buffer.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
        || (!directory && info.nNumberOfLinks != 1)
    {
        return Err(denied());
    }
    acl(file.as_raw_handle())
}
pub(in crate::platform) fn open_one(path: &Path, directory: bool) -> io::Result<File> {
    let file = open_raw(path, directory)?;
    inspect(&file, directory)?;
    Ok(file)
}
fn open_raw(path: &Path, directory: bool) -> io::Result<File> {
    open_shared(path, directory, false)
}
fn open_shared(path: &Path, directory: bool, share_delete: bool) -> io::Result<File> {
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(
            FILE_SHARE_READ
                | if directory { FILE_SHARE_WRITE } else { 0 }
                | if share_delete { FILE_SHARE_DELETE } else { 0 },
        )
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | if directory { FILE_FLAG_BACKUP_SEMANTICS } else { 0 })
        .open(path)
}
/// Only fixed paths beneath the OS installation root are accepted.
pub(in crate::platform) fn open(path: &Path) -> io::Result<File> {
    let _parents = pin_parents(path, true)?;
    open_one(path, false)
}
/// Retains the protected maintenance directory and file until msiexec exits. FILE_SHARE_READ
/// permits installation reads while denying content writes, deletion and rename.
pub(super) struct PinnedFile {
    _file: File,
    _parents: Vec<File>,
}
pub(super) fn pin(path: &Path) -> io::Result<PinnedFile> {
    let parents = pin_parents(path, true)?;
    Ok(PinnedFile {
        _file: open_one(path, false)?,
        _parents: parents,
    })
}
pub(super) fn bytes(file: &mut File, max: u64) -> Result<Vec<u8>, Error> {
    if file.metadata().map_err(|_| Error::Storage)?.len() > max {
        return Err(Error::Limit);
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(|_| Error::Storage)?;
    if bytes.len() as u64 > max {
        return Err(Error::Limit);
    }
    Ok(bytes)
}
fn pin_parents(path: &Path, product: bool) -> io::Result<Vec<File>> {
    if (product && !path.starts_with(root()?))
        || path.components().any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(denied());
    }
    let maintenance = maintenance()?;
    if path.starts_with(&maintenance) && path != maintenance {
        // Administrators/SYSTEM are trusted. Check the maintenance boundary,
        // not every ancestor of Program Files or every transaction directory.
        return Ok(vec![open_one(&maintenance, true)?]);
    }
    Ok(Vec::new())
}
pub(super) fn directory(path: &Path) -> io::Result<()> {
    let _parents = pin_parents(path, true)?;
    if path.exists() {
        return open_one(path, true).map(|_| ());
    }
    let parent = path.parent().ok_or_else(denied)?;
    let _parent = open_one(parent, true)?;
    let descriptor = security::staging_security()?;
    let attrs = descriptor.attrs();
    // SAFETY: trusted fixed child path, explicit protected SYSTEM-only DACL.
    check(unsafe { CreateDirectoryW(wide(path.to_str().ok_or_else(denied)?).as_ptr(), &attrs) })?;
    open_one(path, true).map(|_| ())
}
pub(super) fn entries(path: &Path) -> io::Result<Vec<PathBuf>> {
    let _parents = pin_parents(path, true)?;
    let _directory = open_one(path, true)?;
    std::fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect()
}
pub(super) fn read(path: &Path, max: u64) -> Result<Vec<u8>, Error> {
    let _parents = pin_parents(path, true).map_err(|_| Error::Storage)?;
    // A record is an immutable snapshot published by rename. Windows otherwise
    // lets an observer veto the old worker's terminal delete (Win10 22H2).
    // MSI/package pins still deny delete; only short record reads share it.
    let mut file = open_shared(path, false, true).map_err(|_| Error::Storage)?;
    inspect(&file, false).map_err(|_| Error::Storage)?;
    bytes(&mut file, max)
}
pub(super) fn hash(path: &Path) -> Result<String, Error> {
    let mut file = open(path).map_err(|_| Error::Storage)?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).map_err(|_| Error::Storage)?;
    Ok(hex(&hasher.finalize()))
}
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let _parents = pin_parents(path, true).map_err(|_| Error::Storage)?;
    // Transaction records, staged policy and recovery task definition are
    // snapshots. Packages, executables, and verification artifacts keep the
    // existing staging path and pinning rules.
    if path.extension().is_some_and(|extension| extension == "json")
        || path
            .file_name()
            .is_some_and(|name| name == "policy.rebuilding" || name == "task.xml")
    {
        write_record(path, bytes, inspect).map_err(|error| {
            tracing::error!(%error, os_error = error.raw_os_error(), "cannot publish protected update record");
            Error::Storage
        })?;
        if path.file_name().is_some_and(|name| name == "pending.json") {
            super::invalidate_observation();
        }
        return Ok(());
    }
    let _parent = open_one(path.parent().ok_or(Error::Storage)?, true).map_err(|_| Error::Storage)?;
    let temporary = path.with_extension("new");
    stage(&temporary, bytes, inspect).map_err(|_| Error::Storage)?;
    drop(open(&temporary).map_err(|_| Error::Storage)?);
    // SAFETY: both are fixed children of the pinned protected directory.
    check(unsafe {
        MoveFileExW(
            wide(temporary.to_str().ok_or(Error::Storage)?).as_ptr(),
            wide(path.to_str().ok_or(Error::Storage)?).as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    })
    .map_err(|_| Error::Storage)
}

fn stage(temporary: &Path, bytes: &[u8], validate: fn(&File, bool) -> io::Result<()>) -> io::Result<()> {
    if temporary.exists() {
        // Interrupted write from this protected writer. Validate before removal;
        // sharing denial prevents deleting another writer's in-progress file.
        let stale = open_raw(temporary, false)?;
        validate(&stale, false)?;
        drop(stale);
        std::fs::remove_file(temporary)?;
    }
    // create_new rejects stale files and reparse/hardlink substitutions. The
    // directory's protected DACL applies before any content is written.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH)
        .open(temporary)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_record(path: &Path, bytes: &[u8], validate: fn(&File, bool) -> io::Result<()>) -> io::Result<()> {
    let parent = path.parent().ok_or_else(denied)?;
    let directory = std::fs::OpenOptions::new()
        .access_mode(GENERIC_WRITE | FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent)?;
    validate(&directory, true)?;
    let temporary = path.with_extension("new");
    stage(&temporary, bytes, validate)?;
    // The staging data is durable. Publish with a DELETE handle that admits
    // readers of the new name even if they do not share write access. Request
    // write-through for the rename metadata as well as the explicit parent flush.
    let file = std::fs::OpenOptions::new()
        .access_mode(DELETE | READ_CONTROL | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH)
        .open(&temporary)?;
    validate(&file, false)?;
    replace_record(&file, path)?;
    drop(file);
    // Flush the namespace change after publishing the already-flushed file.
    directory.sync_all()
}

fn rename_info(destination: &Path) -> io::Result<(Vec<usize>, u32)> {
    let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
    if !destination.is_absolute() || name.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let name_bytes = name.len() * size_of::<u16>();
    let length = offset + name_bytes + size_of::<u16>();
    let length_u32 = u32::try_from(length).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut buffer = vec![0usize; length.div_ceil(size_of::<usize>())];
    // SAFETY: usize storage aligns FILE_RENAME_INFO. The allocated tail holds
    // the complete filename and its terminating NUL.
    unsafe {
        let data = buffer.as_mut_ptr();
        let info = data.cast::<FILE_RENAME_INFO>();
        (*info).Anonymous.Flags = FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS;
        (*info).RootDirectory = ptr::null_mut();
        (*info).FileNameLength = name_bytes as u32;
        let tail = data.cast::<u8>().add(offset).cast::<u16>();
        ptr::copy_nonoverlapping(name.as_ptr(), tail, name.len());
        tail.add(name.len()).write(0);
    }
    Ok((buffer, length_u32))
}

fn replace_record(file: &File, destination: &Path) -> io::Result<()> {
    let (buffer, length) = rename_info(destination)?;
    // FileRenameInformationEx is supported starting with Windows 10 1709.
    // SAFETY: the verified file handle and complete aligned rename buffer
    // remain live for the synchronous call.
    check(unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfoEx, buffer.as_ptr().cast(), length) })
}
/// Both names are children of the same protected directory pinned by the caller.
pub(super) fn rename_durable(source: &Path, destination: &Path) -> Result<(), Error> {
    // Windows std::fs::rename can overwrite the archive. MoveFileExW without
    // REPLACE_EXISTING requires an unused name, and WRITE_THROUGH flushes the
    // move before we publish the new record or register the new source.
    let source = wide(source.to_str().ok_or(Error::Storage)?);
    let destination = wide(destination.to_str().ok_or(Error::Storage)?);
    // SAFETY: both buffers are NUL-terminated and live through the call.
    check(unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), MOVEFILE_WRITE_THROUGH) }).map_err(|error| {
        tracing::error!(%error, "cannot rename protected maintenance file");
        Error::Storage
    })
}
pub(super) fn lock() -> Result<Handle, Error> {
    let directory = maintenance().map_err(|_| Error::Storage)?;
    let _parents = pin_parents(&directory, true).map_err(|_| Error::Storage)?;
    let _parent = open_one(&directory, true).map_err(|_| Error::Storage)?;
    let path = directory.join("maintenance.lock");
    let descriptor = security::system_security().map_err(|_| Error::Storage)?;
    let attrs = descriptor.attrs();
    // SAFETY: fixed protected lock, exclusive sharing, non-inheritable.
    let handle = Handle::new(unsafe {
        CreateFileW(
            wide(path.to_str().ok_or(Error::Storage)?).as_ptr(),
            GENERIC_READ | GENERIC_WRITE | READ_CONTROL,
            0,
            &attrs,
            OPEN_ALWAYS,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_WRITE_THROUGH,
            ptr::null_mut(),
        )
    })
    .map_err(|error| match error.raw_os_error() {
        Some(code) if code == ERROR_SHARING_VIOLATION as i32 => Error::Busy,
        _ => {
            tracing::error!(%error, "cannot open exclusive maintenance lock");
            Error::Storage
        }
    })?;
    acl(handle.0).map_err(|_| Error::Storage)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: owned handle, writable information struct.
    check(unsafe { GetFileInformationByHandle(handle.0, &mut info) }).map_err(|_| Error::Storage)?;
    if info.nNumberOfLinks != 1
        || info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0
    {
        return Err(Error::Storage);
    }
    Ok(handle)
}
pub(super) fn created(process: HANDLE) -> Result<u64, Error> {
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    // SAFETY: pinned live process handle and writable FILETIMEs.
    check(unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user) })
        .map_err(|_| Error::Storage)?;
    Ok((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}
/// Task Scheduler's actual DACL, obtained with IRegisteredTask::GetSecurityDescriptor.
pub(super) fn system_only_sddl(sddl: &str) -> io::Result<()> {
    let mut descriptor = ptr::null_mut();
    // SAFETY: parser allocates a descriptor from the OS-returned SDDL.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), 1, &mut descriptor, ptr::null_mut())
    })?;
    // SAFETY: parsed descriptor and interior ACL remain live until LocalFree.
    unsafe {
        let result = (|| {
            let (mut acl, mut present, mut defaulted) = (ptr::null_mut(), 0, 0);
            check(GetSecurityDescriptorDacl(
                descriptor,
                &mut present,
                &mut acl,
                &mut defaulted,
            ))?;
            if present == 0 || acl.is_null() || (*acl).AceCount == 0 {
                return Err(denied());
            }
            for index in 0..u32::from((*acl).AceCount) {
                let mut entry = ptr::null_mut();
                check(GetAce(acl, index, &mut entry))?;
                let header = &*entry.cast::<ACE_HEADER>();
                if header.AceType == 0 {
                    let ace = &*entry.cast::<ACCESS_ALLOWED_ACE>();
                    if IsWellKnownSid(ptr::addr_of!(ace.SidStart).cast_mut().cast(), WinLocalSystemSid) == 0 {
                        return Err(denied());
                    }
                } else if header.AceType != 1 {
                    return Err(denied());
                }
            }
            Ok(())
        })();
        LocalFree(descriptor);
        result
    }
}
/// Windows Installer's protected cache is the only additional read-only root.
/// Paths come exclusively from MsiGetProductInfo(LocalPackage), never IPC.
pub(super) fn cached_msi(path: &Path, installer: &Path) -> io::Result<File> {
    if !path
        .parent()
        .is_some_and(|p| p.as_os_str().eq_ignore_ascii_case(installer.as_os_str()))
        || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("msi"))
    {
        return Err(denied());
    }
    let _parents = pin_parents(path, false)?;
    open_one(path, false)
}

/// Background only: caller owns the maintenance lock and has joined collection
/// before staging any new Ready artifact. Pending recovery owns all its files.
pub(super) fn prune_completed(current_build: u64) -> Result<bool, Error> {
    let maintenance = maintenance().map_err(|_| Error::Storage)?;
    prune_at(&maintenance, current_build, open_one)
}
fn prune_at(
    maintenance: &Path,
    current_build: u64,
    mut open: impl FnMut(&Path, bool) -> io::Result<File>,
) -> Result<bool, Error> {
    if maintenance.join("pending.json").exists() {
        return Ok(false);
    }
    let cache = maintenance.join("cache");
    let prior = if cache.exists() {
        let _cache = open(&cache, true).map_err(|_| Error::Storage)?;
        std::fs::read_dir(&cache)
            .map_err(|_| Error::Storage)?
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u64>().ok())
            .filter(|build| *build < current_build)
            .max()
    } else {
        None
    };
    for (name, transactions) in [("transactions", true), ("cache", false)] {
        let root = maintenance.join(name);
        if !root.exists() {
            continue;
        }
        let _root = open(&root, true).map_err(|_| Error::Storage)?;
        for child in std::fs::read_dir(&root).map_err(|_| Error::Storage)? {
            let child = child.map_err(|_| Error::Storage)?;
            let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                return Err(Error::Storage);
            };
            let obsolete = if transactions {
                super::valid_transaction(&name)
            } else {
                name.parse::<u64>()
                    .is_ok_and(|build| build != current_build && Some(build) != prior && build.to_string() == name)
            };
            if obsolete {
                remove_tree(&child.path(), &mut open)?;
            }
        }
    }
    {
        // No Ready selection survives a service restart. Reclaim the fixed
        // download slot (including an interrupted atomic write) and orphaned
        // authorization only after ruling out a pending transaction.
        for name in [
            "downloads/candidate.msi",
            "downloads/candidate.new",
            "msi-authorization.json",
        ] {
            let path = maintenance.join(name);
            if path.exists() {
                let file = open(&path, false).map_err(|_| Error::Storage)?;
                drop(file);
                std::fs::remove_file(path).map_err(|_| Error::Storage)?;
            }
        }
    }
    Ok(true)
}
fn remove_tree(path: &Path, open: &mut impl FnMut(&Path, bool) -> io::Result<File>) -> Result<(), Error> {
    let directory = open(path, true).map_err(|_| Error::Storage)?;
    for child in std::fs::read_dir(path).map_err(|_| Error::Storage)? {
        let child = child.map_err(|_| Error::Storage)?;
        if child.file_type().map_err(|_| Error::Storage)?.is_dir() {
            remove_tree(&child.path(), open)?;
        } else {
            let file = open(&child.path(), false).map_err(|_| Error::Storage)?;
            drop(file);
            std::fs::remove_file(child.path()).map_err(|_| Error::Storage)?;
        }
    }
    drop(directory);
    std::fs::remove_dir(path).map_err(|_| Error::Storage)
}

/// The protected-directory ACL policy applied to an in-memory SDDL descriptor.
#[cfg(test)]
pub(in crate::platform) fn sddl_policy(sddl: &str) -> io::Result<()> {
    let mut descriptor = ptr::null_mut();
    // SAFETY: in-memory descriptor parser, with no filesystem/security setting changes.
    check(unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(sddl).as_ptr(), 1, &mut descriptor, ptr::null_mut())
    })?;
    let result = (|| {
        let (mut owner, mut dacl, mut present, mut defaulted) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
        // SAFETY: descriptor remains allocated through the complete policy check.
        unsafe {
            check(GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted))?;
            check(GetSecurityDescriptorDacl(
                descriptor,
                &mut present,
                &mut dacl,
                &mut defaulted,
            ))?;
        }
        if present == 0 {
            return Err(denied());
        }
        acl_policy(owner, dacl)
    })();
    // SAFETY: free exactly the descriptor allocated by the parser.
    unsafe {
        LocalFree(descriptor);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn record_rename_info_uses_absolute_terminated_utf16_and_byte_length() {
        let destination = Path::new(r"C:\Oink\记录🦀.json");
        let expected: Vec<u16> = destination.as_os_str().encode_wide().chain(Some(0)).collect();
        let (buffer, length) = rename_info(destination).unwrap();
        let offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
        assert_eq!(length as usize, offset + size_of_val(expected.as_slice()));
        // SAFETY: rename_info allocated and initialized this header and path.
        unsafe {
            let info = &*buffer.as_ptr().cast::<FILE_RENAME_INFO>();
            assert_eq!(
                info.Anonymous.Flags,
                FILE_RENAME_FLAG_REPLACE_IF_EXISTS | FILE_RENAME_FLAG_POSIX_SEMANTICS
            );
            assert!(info.RootDirectory.is_null());
            assert_eq!(
                info.FileNameLength as usize,
                size_of_val(expected.as_slice()) - size_of::<u16>()
            );
            let name = buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>();
            assert_eq!(std::slice::from_raw_parts(name, expected.len()), expected);
        }
        for invalid in [Path::new("pending.json"), Path::new("C:\\pending\0.json")] {
            assert_eq!(rename_info(invalid).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn record_replacement_preserves_a_delete_sharing_readers_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path();
        let _parent_pin = open_raw(parent, true).unwrap();
        let path = parent.join("pending.json");
        // The temporary test directory belongs to the test user. Exercise the
        // same file and directory I/O while bypassing only the product ACL check.
        let write = |bytes| write_record(&path, bytes, |_, _| Ok(()));
        write(b"old snapshot").unwrap();
        let mut observer = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&path)
            .unwrap();
        let mut reader = open_shared(&path, false, true).unwrap();
        write(b"new snapshot").unwrap();
        assert_eq!(bytes(&mut observer, 64).unwrap(), b"old snapshot");
        assert_eq!(bytes(&mut reader, 64).unwrap(), b"old snapshot");
        assert_eq!(
            bytes(&mut open_shared(&path, false, true).unwrap(), 64).unwrap(),
            b"new snapshot"
        );
        assert!(!path.with_extension("new").exists());
    }

    #[test]
    fn record_replacement_reports_a_reader_that_denies_delete_sharing() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pending.json");
        std::fs::write(&path, b"old snapshot").unwrap();
        let mut reader = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&path)
            .unwrap();
        let write = |bytes| write_record(&path, bytes, |_, _| Ok(()));
        let error = write(b"new snapshot").unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32), "{error}");
        assert_eq!(bytes(&mut reader, 64).unwrap(), b"old snapshot");
        assert_eq!(std::fs::read(&path).unwrap(), b"old snapshot");
        drop(reader);
        write(b"new snapshot").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new snapshot");
    }

    #[test]
    fn legacy_msi_move_leaves_one_source_and_never_overwrites_an_existing_release() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let _parent = open_raw(root, true).unwrap();
        let legacy = root.join("package.msi");
        let release = root.join("Oink-0.3.8-windows-x64.msi");
        std::fs::write(&legacy, b"verified").unwrap();
        rename_durable(&legacy, &release).unwrap();
        assert!(!legacy.exists());
        assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
        std::fs::write(&legacy, b"different").unwrap();
        assert!(rename_durable(&legacy, &release).is_err());
        assert_eq!(std::fs::read(&release).unwrap(), b"verified");
        assert_eq!(std::fs::read(&legacy).unwrap(), b"different");
    }

    #[test]
    fn staging_retention_is_bounded_across_updates_and_restart_preserves_rollback_cache() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for directory in ["cache/31", "transactions", "downloads"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        std::fs::write(root.join("cache/31/package.msi"), b"prior package").unwrap();
        std::fs::write(root.join("last-result.json"), b"result").unwrap();
        std::fs::write(root.join("policy.json"), b"policy").unwrap();
        // Same traversal/sharing behavior, with only the privileged ACL check
        // replaced for an isolated ordinary-user filesystem fixture.
        for current in 31..35 {
            let next = current + 1;
            let cache = root.join(format!("cache/{next}"));
            std::fs::create_dir(&cache).unwrap();
            std::fs::write(
                cache.join(format!("Oink-0.3.8-inhouse.{next}-windows-x64.msi")),
                b"new package",
            )
            .unwrap();
            let tx = root.join(format!("transactions/{next:032x}/candidate-check"));
            std::fs::create_dir_all(&tx).unwrap();
            std::fs::write(tx.join("unpacked.bin"), b"inventory fixture").unwrap();
            std::fs::write(root.join("downloads/candidate.msi"), b"download").unwrap();
            assert!(prune_at(root, next, open_raw).unwrap());
            assert_eq!(std::fs::read_dir(root.join("cache")).unwrap().count(), 2);
            assert_eq!(std::fs::read_dir(root.join("transactions")).unwrap().count(), 0);
        }
        assert_eq!(std::fs::read_dir(root.join("cache")).unwrap().count(), 2);
        assert_eq!(std::fs::read_dir(root.join("transactions")).unwrap().count(), 0);
        std::fs::write(root.join("downloads/candidate.new"), b"interrupted write").unwrap();
        std::fs::write(root.join("msi-authorization.json"), b"orphan").unwrap();
        assert!(prune_at(root, 35, open_raw).unwrap());
        assert!(prune_at(root, 35, open_raw).unwrap()); // Idempotent restart.
        assert_eq!(std::fs::read_dir(root.join("transactions")).unwrap().count(), 0);
        assert_eq!(std::fs::read_dir(root.join("downloads")).unwrap().count(), 0);
        assert!(!root.join("msi-authorization.json").exists());
        for file in [
            "cache/34/Oink-0.3.8-inhouse.34-windows-x64.msi",
            "cache/35/Oink-0.3.8-inhouse.35-windows-x64.msi",
            "last-result.json",
            "policy.json",
        ] {
            assert!(root.join(file).exists(), "{file}");
        }
    }
    #[test]
    fn startup_cleanup_preserves_everything_while_recovery_is_pending() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        let tx = root.join("transactions/0123456789abcdef0123456789abcdef");
        std::fs::create_dir_all(&tx).unwrap();
        std::fs::write(tx.join("worker.exe"), b"never executed").unwrap();
        std::fs::write(root.join("pending.json"), b"recovery owns this tree").unwrap();
        assert!(!prune_at(root, 35, |_, _| panic!("must not open pending trees")).unwrap());
        assert!(tx.join("worker.exe").exists());
        assert!(root.join("pending.json").exists());
    }
    #[test]
    fn staging_acl_rejects_user_ownership_and_any_unprivileged_write_right() {
        let inspect = sddl_policy;
        assert!(inspect("O:SYG:SYD:P(A;OICI;FA;;;SY)").is_ok());
        assert!(inspect("O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)").is_ok());
        assert!(inspect("O:SYG:SYD:P(D;;FA;;;BU)(A;;FA;;;SY)").is_ok());
        assert!(inspect("O:SYG:SYD:P(A;;FA;;;SY)(OA;;GR;;;AU)").is_ok());
        assert!(inspect("O:SYG:SYD:P(A;;FA;;;SY)(OA;;GR;00000000-0000-0000-0000-000000000001;;AU)").is_ok());
        for descriptor in [
            "O:BUG:BUD:P(A;;FA;;;SY)",
            "O:SYG:SYD:P(A;;FA;;;SY)(A;;GW;;;BU)",
            "O:SYG:SYD:P(A;;FA;;;SY)(A;;WD;;;WD)",
            "O:SYG:SYD:P(A;;FA;;;SY)(OA;;GW;;;AU)",
            "O:SYG:SYD:P(A;;FA;;;SY)(OA;;GW;00000000-0000-0000-0000-000000000001;;AU)",
            "O:SYG:SYD:NO_ACCESS_CONTROL",
        ] {
            assert!(inspect(descriptor).is_err(), "{descriptor}");
        }
    }
    #[test]
    fn native_task_dacl_requires_system_only() {
        assert!(system_only_sddl("O:SYG:SYD:P(A;;GA;;;SY)").is_ok());
        for descriptor in [
            "O:SYG:SYD:P(A;;GA;;;SY)(A;;GA;;;BA)",
            "O:SYG:SYD:P(A;;GA;;;WD)",
            "O:SYG:SYD:P",
        ] {
            assert!(system_only_sddl(descriptor).is_err());
        }
    }
    #[test]
    fn record_snapshot_does_not_veto_terminal_delete() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("pending.json");
        std::fs::write(&path, b"committed snapshot").unwrap();
        let mut reader = open_shared(&path, false, true).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(bytes(&mut reader, 64).unwrap(), b"committed snapshot");
    }
    #[test]
    fn staging_handle_denies_writes_rename_and_delete_but_allows_installer_reads() {
        let directory = std::env::temp_dir().join(format!("oink-pin-unit-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("package.msi");
        std::fs::write(&path, b"isolated bytes, never executed").unwrap();
        // Same open flags as production, bypassing only its installation-root
        // and privileged-owner policy for this isolated ordinary-user fixture.
        let pinned = PinnedFile {
            _file: open_raw(&path, false).unwrap(),
            _parents: vec![open_raw(&directory, true).unwrap()],
        };
        assert!(std::fs::read(&path).is_ok());
        assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
        assert!(std::fs::rename(&path, directory.join("replaced.msi")).is_err());
        assert!(std::fs::remove_file(&path).is_err());
        assert!(std::fs::rename(&directory, directory.with_extension("moved")).is_err());
        drop(pinned);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
    #[test]
    fn actual_hardlink_and_untrusted_root_are_rejected_without_product_access() {
        let directory = std::env::temp_dir().join(format!("oink-update-unit-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let file = directory.join("payload");
        let link = directory.join("alias");
        std::fs::write(&file, b"isolated test").unwrap();
        std::fs::hard_link(&file, &link).unwrap();
        let handle = File::open(&file).unwrap();
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: isolated test file handle, writable metadata storage.
        let queried = unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut info) };
        assert_ne!(queried, 0);
        assert_eq!(info.nNumberOfLinks, 2);
        assert!(inspect(&handle, false).is_err());
        assert!(open(&file).is_err());
        drop(handle);
        std::fs::remove_file(link).unwrap();
        std::fs::remove_file(file).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
