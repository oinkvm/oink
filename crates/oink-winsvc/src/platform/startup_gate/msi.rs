//! Read-only MSI signal. Its SYSTEM boundary separates it from same-named
//! objects that an interactive user can create in another namespace.

use super::{Handle, check, security, wide};
use std::{io, ptr};
use windows_sys::Win32::{
    Foundation::{HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Security::{
        Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
        CreateWellKnownSid, OWNER_SECURITY_INFORMATION, SECURITY_MAX_SID_SIZE, WinLocalSystemSid,
    },
    Storage::FileSystem::{READ_CONTROL, SYNCHRONIZE},
    System::Threading::{
        AddSIDToBoundaryDescriptor, ClosePrivateNamespace, CreateBoundaryDescriptorW, DeleteBoundaryDescriptor,
        INFINITE, OpenEventW, OpenMutexW, OpenPrivateNamespaceW, ReleaseMutex, WaitForSingleObject,
    },
};

// The MSI holder and this reader share the w38-msi-switch-signal contract.
const ALIAS: &str = "Oink.MSI.StartupSwitching.v1";
const RECOVERY: &str = "Oink.MSI.BootRecovery.v1";
const READ_SIGNAL: u32 = SYNCHRONIZE | READ_CONTROL;

struct Boundary(HANDLE);
impl Drop for Boundary {
    fn drop(&mut self) {
        // SAFETY: owns the current descriptor pointer, including after AddSID.
        unsafe { DeleteBoundaryDescriptor(self.0) };
    }
}

struct Namespace(HANDLE);
impl Drop for Namespace {
    fn drop(&mut self) {
        // SAFETY: owns a reader's namespace handle. Zero closes this reference
        // without destroying the SYSTEM holder's namespace.
        unsafe { ClosePrivateNamespace(self.0, 0) };
    }
}

pub(super) fn active() -> io::Result<bool> {
    active_in(ALIAS)
}

#[derive(Debug)]
pub struct BootRecovery {
    running: Handle,
    removed: Handle,
}

impl BootRecovery {
    /// Wait on the startup worker thread; the HWND/message loop is independent.
    pub fn wait(self) -> io::Result<bool> {
        self.finished(INFINITE)?
            .ok_or_else(|| io::Error::other("invalid boot recovery wait result"))
    }

    fn finished(&self, timeout: u32) -> io::Result<Option<bool>> {
        // SAFETY: the handles are authenticated kernel objects held for this wait.
        unsafe {
            match WaitForSingleObject(self.running.0, timeout) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_ABANDONED => {
                    check(ReleaseMutex(self.running.0))?;
                    Ok(Some(false))
                }
                WAIT_OBJECT_0 => {
                    check(ReleaseMutex(self.running.0))?;
                    match WaitForSingleObject(self.removed.0, 0) {
                        WAIT_OBJECT_0 => Ok(Some(true)),
                        WAIT_TIMEOUT => Ok(Some(false)),
                        _ => Err(io::Error::last_os_error()),
                    }
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

pub(super) fn boot_recovery() -> io::Result<Option<BootRecovery>> {
    let open = || -> io::Result<Option<BootRecovery>> {
        let _namespace = open_namespace(RECOVERY)?;
        let mutex = wide(&format!("{RECOVERY}\\Running"));
        let event = wide(&format!("{RECOVERY}\\Removed"));
        // SAFETY: fixed names inside the SYSTEM private namespace. A waiter
        // releases only its own mutex acquisition; it cannot release the runner's.
        let running = Handle::new(unsafe { OpenMutexW(READ_SIGNAL, 0, mutex.as_ptr()) })?;
        // SAFETY: the fixed, NUL-terminated event name lives across the call.
        let removed = Handle::new(unsafe { OpenEventW(READ_SIGNAL, 0, event.as_ptr()) })?;
        if !system_owned(&running)? || !system_owned(&removed)? {
            return Ok(None);
        }
        let recovery = BootRecovery { running, removed };
        Ok(recovery.finished(0)?.is_none().then_some(recovery))
    };
    match open() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result,
    }
}

fn active_in(alias: &str) -> io::Result<bool> {
    probe(alias).or_else(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(error)
        }
    })
}

fn probe(alias: &str) -> io::Result<bool> {
    let _namespace = open_namespace(alias)?;
    let event = wide(&format!("{alias}\\Active"));
    // SAFETY: exact name under the open private namespace, query/sync only.
    let handle = Handle::new(unsafe { OpenEventW(READ_SIGNAL, 0, event.as_ptr()) })?;
    system_owned(&handle)
}

fn open_namespace(alias: &str) -> io::Result<Namespace> {
    let name = wide(alias);
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut bytes = size_of_val(&sid) as u32;
    // SAFETY: aligned SID storage and a writable size matched to the buffer.
    check(unsafe { CreateWellKnownSid(WinLocalSystemSid, ptr::null_mut(), sid.as_mut_ptr().cast(), &mut bytes) })?;
    // SAFETY: the NUL-terminated name lives across the call.
    let descriptor = unsafe { CreateBoundaryDescriptorW(name.as_ptr(), 0) };
    if descriptor.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut boundary = Boundary(descriptor);
    // SAFETY: the API may replace the descriptor pointer. The initialized SID
    // remains live across the call.
    check(unsafe { AddSIDToBoundaryDescriptor(&mut boundary.0, sid.as_mut_ptr().cast()) })?;
    // SAFETY: the boundary and alias remain live. Windows checks this caller
    // against the creator's DACL when opening an existing namespace.
    let namespace = unsafe { OpenPrivateNamespaceW(boundary.0, name.as_ptr()) };
    if namespace.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Namespace(namespace))
}

fn system_owned(handle: &Handle) -> io::Result<bool> {
    let (mut owner, mut descriptor) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: authenticate the kernel event on the same open handle. The OS
    // supplies the descriptor containing owner, and LocalFree releases it.
    unsafe {
        let code = GetSecurityInfo(
            handle.0,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut descriptor,
        );
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let trusted = !owner.is_null() && security::system_sid(owner);
        LocalFree(descriptor);
        Ok(trusted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_namespace_is_inactive() {
        let alias = format!("{ALIAS}.Test.{}", std::process::id());
        assert!(!active_in(&alias).unwrap());
    }
}
