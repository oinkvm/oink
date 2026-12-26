//! Windows capture-only child. Anonymous inherited pipes carry one fixed numeric
//! fatal record. Only the per-user agent starts it; it has no HTTPS entry point.
use oink_telemetry::{capture::Manifest, *};
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicPtr, AtomicU32, Ordering},
    },
};
use windows_sys::Win32::{
    Foundation::*,
    Security::*,
    System::{Diagnostics::Debug::*, JobObjects::*, Threading::*},
};
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    schema: u16,
    pid: u32,
    generation: u64,
    report_generation: u64,
    local: Option<crate::local::Target>,
    component: Component,
    root: PathBuf,
    build: BuildContext,
    manifest: Manifest,
}
#[derive(Debug)]
struct Pipes {
    generation: u64,
    input: ChildStdin,
    output: ChildStdout,
}
static PIPES: Mutex<Option<Pipes>> = Mutex::new(None);

/// The crashed thread and the handoff thread share only these. A crashed thread
/// may be out of stack or hold the heap or any other lock, so it stores its
/// values here, signals and waits; everything else runs on the handoff thread.
static WAKE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static DONE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());
static CRASHED_THREAD: AtomicU32 = AtomicU32::new(0);
static CODE: AtomicU32 = AtomicU32::new(0);
static POINTERS: AtomicPtr<EXCEPTION_POINTERS> = AtomicPtr::new(std::ptr::null_mut());

/// Start the handoff thread, once per process. It then waits for the lifetime of
/// the process, so its events are never closed. Without it no crash is recorded.
pub(crate) fn start_handoff() {
    // SAFETY: two unnamed manual-reset events, initially unsignalled.
    let (wake, done) = unsafe {
        (
            CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
            CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()),
        )
    };
    if wake.is_null() || done.is_null() {
        return;
    }
    DONE.store(done, Ordering::Relaxed);
    WAKE.store(wake, Ordering::Release);
    let started = std::thread::Builder::new()
        .name("oink-crash-handoff".into())
        .spawn(record_crash);
    if started.is_err() {
        WAKE.store(std::ptr::null_mut(), Ordering::Relaxed);
    }
}

/// Called by the last-chance exception filter on the crashed thread. The process
/// is held for at most two seconds while the collector reads it.
pub(crate) fn hand_over(info: *const EXCEPTION_POINTERS, code: u32) {
    let wake = WAKE.load(Ordering::Acquire);
    if wake.is_null() {
        return;
    }
    // SAFETY: current thread ID has no preconditions.
    let thread = unsafe { GetCurrentThreadId() };
    match CRASHED_THREAD.compare_exchange(0, thread, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => {
            CODE.store(code, Ordering::Relaxed);
            POINTERS.store(info.cast_mut(), Ordering::Release);
            // SAFETY: the event is never closed.
            unsafe { SetEvent(wake) };
        }
        // This thread crashed again on its way out.
        Err(first) if first == thread => return,
        // Leaving now would end the process while the first crash is being read.
        Err(_) => {}
    }
    // SAFETY: the event is never closed; bounded wait on a dying process.
    unsafe { WaitForSingleObject(DONE.load(Ordering::Relaxed), 2000) };
}

fn record_crash() {
    // SAFETY: the events are never closed.
    if unsafe { WaitForSingleObject(WAKE.load(Ordering::Acquire), INFINITE) } != WAIT_OBJECT_0 {
        return;
    }
    let info = POINTERS.load(Ordering::Acquire);
    let code = CODE.load(Ordering::Relaxed);
    // Nothing here allocates: the crashed thread may hold the heap lock.
    let mut guard = PIPES.try_lock();
    let pipes = match &mut guard {
        Ok(slot) => slot.as_mut(),
        Err(_) => None,
    };
    let sent = pipes.and_then(|pipes| {
        let mut request = [0u8; 32];
        request[..8].copy_from_slice(&pipes.generation.to_le_bytes());
        request[8..12].copy_from_slice(&CRASHED_THREAD.load(Ordering::Relaxed).to_le_bytes());
        request[12..16].copy_from_slice(&code.to_le_bytes());
        request[16..24].copy_from_slice(&(info as usize as u64).to_le_bytes());
        request[24..32].copy_from_slice(&now().to_le_bytes());
        pipes.input.write_all(&request).ok().map(|()| &mut pipes.output)
    });
    crate::capsule::native_exception(code);
    if let Some(output) = sent {
        // One byte once the process has been read, or the end of a dead collector.
        let _ = output.read_exact(&mut [0]);
    }
    // SAFETY: the event is never closed.
    unsafe { SetEvent(DONE.load(Ordering::Relaxed)) };
}
#[derive(Debug)]
pub struct Collector {
    child: Child,
}
impl Collector {
    pub fn start(
        executable: &Path,
        root: &Path,
        consent: ReportConsent,
        build: BuildContext,
        manifest: &Manifest,
        component: Component,
    ) -> Result<Self> {
        Self::start_with_local(executable, root, consent, build, manifest, component, None)
    }
    pub fn start_with_local(
        executable: &Path,
        root: &Path,
        consent: ReportConsent,
        build: BuildContext,
        manifest: &Manifest,
        component: Component,
        local: Option<crate::local::Target>,
    ) -> Result<Self> {
        if !crate::local::local_path(root)
            || (!consent.granted() && local.is_none())
            || !matches!(component, Component::Agent | Component::UiRust)
            || !allowed_process(std::process::id())
        {
            return Err(Error::Disabled);
        }
        let config = Config {
            schema: 1,
            pid: std::process::id(),
            generation: consent.generation.max(1),
            report_generation: if consent.granted() { consent.generation } else { 0 },
            local,
            component,
            root: root.to_path_buf(),
            build,
            manifest: manifest.clone(),
        };
        let mut bytes = serde_json::to_vec(&config).map_err(|_| Error::Invalid)?;
        if bytes.len() > 8192 {
            return Err(Error::Limit);
        }
        bytes.push(b'\n');
        let mut pipes = PIPES.lock().map_err(|_| Error::Io)?;
        if pipes.is_some() {
            return Err(Error::Busy);
        }
        let mut collector = Self {
            child: collector_command(executable).spawn().map_err(|_| Error::Io)?,
        };
        let mut input = collector.child.stdin.take().ok_or(Error::Io)?;
        let output = collector.child.stdout.take().ok_or(Error::Io)?;
        input.write_all(&bytes).map_err(|_| Error::Io)?;
        *pipes = Some(Pipes {
            generation: config.generation,
            input,
            output,
        });
        Ok(collector)
    }
}
fn collector_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // This pipe-only child is armed on consent, before any crash.
        // Redirected stdio alone still allocates a visible console when
        // launched by the GUI or detached backend on Windows 11.
        .creation_flags(CREATE_NO_WINDOW);
    command
}

impl Drop for Collector {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Reap our capture-only child on opt-out and orderly shutdown.
        let _ = self.child.wait();
        if let Ok(mut pipes) = PIPES.try_lock() {
            pipes.take();
        }
    }
}
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this guard owns a non-null handle returned by Windows.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
fn token(process: HANDLE) -> Option<(Handle, Vec<usize>)> {
    let mut handle = std::ptr::null_mut();
    // SAFETY: valid process handle; output handle owned by the guard below.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut handle) } == 0 {
        return None;
    }
    let guard = Handle(handle);
    let mut bytes = vec![0usize; 64];
    let mut needed = 0;
    // SAFETY: aligned fixed buffer and correct byte size for TOKEN_USER.
    if unsafe {
        GetTokenInformation(
            handle,
            TokenUser,
            bytes.as_mut_ptr().cast(),
            (bytes.len() * std::mem::size_of::<usize>()) as u32,
            &mut needed,
        )
    } == 0
    {
        return None;
    }
    Some((guard, bytes))
}
pub fn allowed_process(pid: u32) -> bool {
    // SAFETY: read-only process query; failure is off, never privilege escalation.
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) });
    if process.0.is_null() {
        return false;
    }
    let Some((_guard, other)) = token(process.0) else {
        return false;
    };
    // SAFETY: the successful token query initialized TOKEN_USER in an aligned buffer.
    let sid = unsafe { (*other.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    for known in [WinLocalSystemSid, WinLocalServiceSid, WinNetworkServiceSid] {
        // SAFETY: token query owns a valid SID for this buffer lifetime.
        if unsafe { IsWellKnownSid(sid, known) } != 0 {
            return false;
        }
    }
    // SAFETY: current-process pseudo handle requires no close.
    let Some((_current, own)) = token(unsafe { GetCurrentProcess() }) else {
        return false;
    };
    // SAFETY: both SID pointers remain owned by live token-query buffers.
    unsafe { EqualSid(sid, (*own.as_ptr().cast::<TOKEN_USER>()).User.Sid) != 0 }
}
fn memory_job() -> Result<Handle> {
    // SAFETY: unnamed job and initialized limit structure. The process holds this
    // guard for its entire lifetime; job assignment/limit failures fail closed.
    unsafe {
        let job = Handle(CreateJobObjectW(std::ptr::null(), std::ptr::null()));
        if job.0.is_null() {
            return Err(Error::Io);
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = 512 * 1024 * 1024;
        if SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
            || AssignProcessToJobObject(job.0, GetCurrentProcess()) == 0
        {
            return Err(Error::Io);
        }
        Ok(job)
    }
}
/// Read while the crashed thread waits. None for a thread without a name, or
/// when the process ended first.
fn thread_name(process: u32, thread: u32) -> Option<ThreadName> {
    // SAFETY: query-only handle; the guard owns it.
    let handle = Handle(unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, thread) });
    // SAFETY: the handle is checked first; the ID may have been reused elsewhere.
    if handle.0.is_null() || unsafe { GetProcessIdOfThread(handle.0) } != process {
        return None;
    }
    let mut text = std::ptr::null_mut();
    // SAFETY: valid handle and output; success returns a NUL-terminated string
    // that this function frees.
    if unsafe { GetThreadDescription(handle.0, &mut text) } < 0 || text.is_null() {
        return None;
    }
    // SAFETY: reads up to and including the terminator, then releases the string.
    let name = unsafe {
        let length = (0..).take_while(|i| *text.add(*i) != 0).count();
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        name
    };
    (!name.is_empty()).then(|| ThreadName::identify(&name))
}
/// Binary entry point. Errors have fixed exit status and no payload/path logging.
pub fn run() -> Result<()> {
    let _memory_limit = memory_job()?;
    let mut input = std::io::stdin().lock();
    let mut config = Vec::new();
    for _ in 0..8193 {
        let mut b = [0];
        input.read_exact(&mut b).map_err(|_| Error::Io)?;
        if b[0] == b'\n' {
            break;
        }
        config.push(b[0]);
    }
    if config.len() > 8192 {
        return Err(Error::Limit);
    }
    let config: Config = serde_json::from_slice(&config).map_err(|_| Error::Invalid)?;
    if config.schema != 1
        || !crate::local::local_path(&config.root)
        || config.generation == 0
        || config.local.as_ref().is_some_and(|target| !target.valid())
        || !matches!(config.component, Component::Agent | Component::UiRust)
        || config.build.app_version != config.manifest.version
        || !allowed_process(config.pid)
    {
        return Err(Error::Disabled);
    }
    // SAFETY: holds the exact process object before waiting; PID reuse cannot
    // redirect capture. Windows validates requested access and the PID.
    let process = Handle(unsafe {
        OpenProcess(
            PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE,
            0,
            config.pid,
        )
    });
    if process.0.is_null() {
        return Err(Error::Io);
    }
    let mut request = [0; 32];
    input.read_exact(&mut request).map_err(|_| Error::Io)?;
    let generation = u64::from_le_bytes(request[..8].try_into().unwrap());
    if generation != config.generation {
        return Err(Error::Stale);
    }
    let thread = u32::from_le_bytes(request[8..12].try_into().unwrap());
    let exception_code = u32::from_le_bytes(request[12..16].try_into().unwrap());
    let pointer = u64::from_le_bytes(request[16..24].try_into().unwrap());
    let at = u64::from_le_bytes(request[24..32].try_into().unwrap());
    if pointer == 0 || at > now() || now().saturating_sub(at) > 10 {
        return Err(Error::Invalid);
    }
    let name = thread_name(config.pid, thread);
    let lease = crate::staging::Lease {
        generation: config.report_generation,
        collected_at: at,
        build: config.build,
        component: config.component,
    };
    if let Some(local) = config.local.as_ref() {
        let mut crash = SafeCrash::empty(
            lease.build,
            config.component,
            CrashKind::NativeException,
            crate::dump::exception_class(exception_code),
        );
        crash.exception_code = Some(exception_code);
        crash.thread = name.clone();
        // Commit the numeric exception before dump work so watchdog/IO failure
        // still leaves a real crash summary for the next diagnostics archive.
        let _ = crate::local::write(local, crash, at, thread);
    }
    restrict_directory(&config.root)?;
    let mut writer = crate::staging::Writer::reserve(&config.root, lease)?;
    let exception = MINIDUMP_EXCEPTION_INFORMATION {
        ThreadId: thread,
        ExceptionPointers: pointer as usize as *mut _,
        ClientPointers: 1,
    };
    let callback = MINIDUMP_CALLBACK_INFORMATION {
        CallbackRoutine: Some(write_callback),
        CallbackParam: (&mut writer as *mut crate::staging::Writer).cast(),
    };
    // Time budget complements the OS memory limit. Kernel delete-on-close owns
    // cleanup independently of this thread, including abort/OOM/forced kills.
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(15));
        std::process::exit(2);
    });
    // SAFETY: exact held process, exception pointer belongs to it (ClientPointers),
    // synchronous callback and writer live throughout. All writes use capped IO.
    let ok = unsafe {
        MiniDumpWriteDump(
            process.0,
            config.pid,
            std::ptr::null_mut(),
            MiniDumpNormal,
            &exception,
            std::ptr::null(),
            &callback,
        )
    };
    // The target only waits for dump capture, never for stack processing.
    // Unflushed, the byte stays in Rust's line buffer until this process ends.
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(&[1]).and_then(|()| stdout.flush());
    // On failure the summary written above stays, with the thread's name.
    let _ = if ok != 0 {
        writer.project_with_local(&config.manifest, config.local.as_ref(), thread, name)
    } else {
        // project also deletes failed/partial raw material.
        writer.project(&config.manifest)
    };
    Ok(())
}
unsafe extern "system" fn write_callback(
    context: *mut std::ffi::c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> i32 {
    if context.is_null() || input.is_null() || output.is_null() {
        return 0;
    }
    // SAFETY: DbgHelp supplies valid callback structures for the synchronous call.
    let kind = unsafe { (*input).CallbackType } as i32;
    match kind {
        kind if kind == IoStartCallback => {
            // SAFETY: this callback kind initializes the Status union member.
            unsafe { (*output).Anonymous.Status = 1 };
            1
        } // S_FALSE selects custom IO.
        kind if kind == IoWriteAllCallback => {
            // SAFETY: this union arm is defined by IoWriteAllCallback.
            let io = unsafe { (*input).Anonymous.Io };
            if io.Buffer.is_null() || io.BufferBytes as u64 > crate::dump::MAX_DUMP {
                return 0;
            }
            // SAFETY: DbgHelp's valid buffer exists for this callback duration.
            let bytes = unsafe { std::slice::from_raw_parts(io.Buffer.cast::<u8>(), io.BufferBytes as usize) };
            // SAFETY: the callback exclusively borrows the synchronous writer.
            let ok = unsafe { &mut *context.cast::<crate::staging::Writer>() }
                .write_at(io.Offset, bytes)
                .is_ok();
            // SAFETY: IoWriteAllCallback returns its HRESULT in Status.
            unsafe { (*output).Anonymous.Status = if ok { 0 } else { 0x8000_4004u32 as i32 } };
            i32::from(ok)
        }
        kind if kind == IoFinishCallback => {
            // SAFETY: IoFinishCallback returns its HRESULT in Status.
            unsafe { (*output).Anonymous.Status = 0 };
            1
        }
        _ => 1,
    }
}

/// A protected inheritable DACL for the actual process user. Raw staging must
/// remain private even when a downstream profile chooses a shared parent folder.
pub(crate) fn restrict_directory(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    std::fs::create_dir_all(path).map_err(|_| Error::Io)?;
    // SAFETY: current-process pseudo handle is valid and not owned by this call.
    let (_token, buffer) = token(unsafe { GetCurrentProcess() }).ok_or(Error::Io)?;
    // SAFETY: successful aligned TOKEN_USER query; buffer remains alive below.
    let sid = unsafe { (*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut acl = [0usize; 32];
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: aligned bounded ACL/descriptor storage, valid token SID, terminated
    // path. Protected DACL replaces inherited broad access with this one user.
    let ok = unsafe {
        InitializeAcl(
            acl.as_mut_ptr().cast(),
            std::mem::size_of_val(&acl) as u32,
            ACL_REVISION,
        ) != 0
            && AddAccessAllowedAceEx(
                acl.as_mut_ptr().cast(),
                ACL_REVISION,
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                0x1000_0000,
                sid,
            ) != 0
            && InitializeSecurityDescriptor((&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(), 1) != 0
            && SetSecurityDescriptorDacl(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                1,
                acl.as_ptr().cast(),
                0,
            ) != 0
            && SetFileSecurityW(
                name.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
            ) != 0
    };
    if ok { Ok(()) } else { Err(Error::Io) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pipe_child_never_allocates_a_console() {
        const KEY: &str = "OINK_COLLECTOR_CONSOLE_TEST";
        if std::env::var_os(KEY).is_some() {
            // SAFETY: read-only query of this isolated child's own console.
            assert!(unsafe { windows_sys::Win32::System::Console::GetConsoleWindow() }.is_null());
            return;
        }
        let result = super::collector_command(&std::env::current_exe().unwrap())
            .env(KEY, "1")
            .args([
                "--exact",
                "collector::tests::pipe_child_never_allocates_a_console",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
    }
}
