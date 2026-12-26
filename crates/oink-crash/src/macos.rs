//! Attributable Apple .ips projection, separate from local diagnostics' latest()
//! heuristic. Only a prior grant-armed process lifetime may authorize extraction.
use oink_telemetry::{capture::Manifest, *};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{io::Read, path::Path};
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lifetime {
    pub schema: u16,
    pub pid: u32,
    pub launched_at: u64,
    pub armed_at: u64,
    pub generation: u64,
    pub component: Component,
    pub image: ImageSlot,
    pub debug_id: [u8; 16],
    pub build: BuildContext,
}
/// Read only the fixed Mach-O header and its bounded load-command region.
/// Packaged executables are thin 64-bit images; names and symbol tables are
/// neither needed nor read to bind a lifetime to the running executable.
pub fn executable_uuid(path: &Path) -> Option<[u8; 16]> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 32];
    file.read_exact(&mut header).ok()?;
    if header[..4] != [0xcf, 0xfa, 0xed, 0xfe] {
        return None;
    }
    let ncmds = u32::from_le_bytes(header[16..20].try_into().ok()?) as usize;
    let size = u32::from_le_bytes(header[20..24].try_into().ok()?) as usize;
    if size > 64 * 1024 || ncmds > size / 8 {
        return None;
    }
    let mut commands = vec![0u8; size];
    file.read_exact(&mut commands).ok()?;
    let mut at = 0usize;
    let mut found = None;
    for _ in 0..ncmds {
        let command = commands.get(at..at.checked_add(8)?)?;
        let kind = u32::from_le_bytes(command[..4].try_into().ok()?);
        let length = u32::from_le_bytes(command[4..].try_into().ok()?) as usize;
        if length < 8 || !length.is_multiple_of(8) {
            return None;
        }
        let bytes = commands.get(at..at.checked_add(length)?)?;
        if kind == 0x1b {
            if length != 24 || found.is_some() {
                return None;
            }
            let id: [u8; 16] = bytes[8..24].try_into().ok()?;
            if id == [0; 16] {
                return None;
            }
            found = Some(id);
        }
        at += length;
    }
    if at != size {
        return None;
    }
    found
}
#[cfg(target_os = "macos")]
pub fn process_launch(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    // SAFETY: proc_pidinfo writes at most the supplied proc_bsdinfo allocation.
    let size = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            std::mem::size_of::<libc::proc_bsdinfo>() as i32,
        )
    };
    if size != std::mem::size_of::<libc::proc_bsdinfo>() as i32 {
        return None;
    }
    // SAFETY: the exact initialized struct size was returned above.
    Some(unsafe { info.assume_init() }.pbi_start_tvsec)
}
fn timestamp(s: &str) -> Option<u64> {
    if s.len() > 64 {
        return None;
    }
    use time::{
        OffsetDateTime,
        format_description::{parse_borrowed, well_known::Rfc3339},
    };
    let t = OffsetDateTime::parse(s, &Rfc3339).ok().or_else(|| {
        [
            "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond] [offset_hour sign:mandatory][offset_minute]",
            "[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory][offset_minute]",
        ]
        .iter()
        .find_map(|s_format| OffsetDateTime::parse(s, &parse_borrowed::<2>(s_format).ok()?).ok())
    })?;
    u64::try_from(t.unix_timestamp()).ok()
}
pub fn debug_id(s: &str) -> Option<[u8; 16]> {
    if s.len() != 36 || [8, 13, 18, 23].iter().any(|i| s.as_bytes()[*i] != b'-') {
        return None;
    }
    let chars: Vec<_> = s.bytes().filter(|b| *b != b'-').collect();
    let mut id = [0; 16];
    for i in 0..16 {
        id[i] = (chars[i * 2] as char).to_digit(16)? as u8 * 16 + (chars[i * 2 + 1] as char).to_digit(16)? as u8;
    }
    Some(id)
}
pub fn extract(
    bytes: &[u8],
    lifetime: Lifetime,
    consent: ReportConsent,
    manifest: &Manifest,
    now: u64,
) -> Option<(SafeCrash, u64)> {
    extract_with_objc(bytes, lifetime, consent, manifest, now, &[])
}
/// The throw snapshot is auxiliary evidence, never an independent crash candidate.
pub fn extract_with_objc(
    bytes: &[u8],
    lifetime: Lifetime,
    consent: ReportConsent,
    manifest: &Manifest,
    now: u64,
    throws: &[u8],
) -> Option<(SafeCrash, u64)> {
    if bytes.len() > 8 * 1024 * 1024
        || lifetime.schema != 1
        || !consent.granted()
        || lifetime.generation != consent.generation
        || lifetime.build.app_version != manifest.version
        || lifetime.armed_at < lifetime.launched_at
    {
        return None;
    }
    let mut objects = serde_json::Deserializer::from_slice(bytes).into_iter::<Value>();
    let first = objects.next()?.ok()?;
    let raw = objects.next().transpose().ok()?.unwrap_or(first);
    if raw.get("pid")?.as_u64()? != lifetime.pid as u64
        || timestamp(raw.get("procLaunch")?.as_str()?)? != lifetime.launched_at
    {
        return None;
    }
    let at = timestamp(raw.get("captureTime")?.as_str()?)?;
    if at < lifetime.armed_at || at > now || now - at > 7 * 86400 {
        return None;
    }
    let images = raw.get("usedImages")?.as_array()?;
    if images.len() > 4096
        || !images
            .iter()
            .any(|i| i.get("uuid").and_then(Value::as_str).and_then(debug_id) == Some(lifetime.debug_id))
    {
        return None;
    }
    if !manifest
        .images
        .iter()
        .any(|i| i.slot == lifetime.image && i.debug_id == lifetime.debug_id)
    {
        return None;
    }
    let class = match raw.pointer("/exception/type").and_then(Value::as_str) {
        // Rust's own handler turns an overflow of a Rust thread into an abort;
        // the system's worker threads reach this report as they are.
        Some("EXC_BAD_ACCESS") if hit_stack_guard(&raw) => ExceptionClass::StackOverflow,
        Some("EXC_BAD_ACCESS") => ExceptionClass::BadAccess,
        Some("EXC_BAD_INSTRUCTION") => ExceptionClass::BadInstruction,
        Some("EXC_ARITHMETIC") => ExceptionClass::Arithmetic,
        Some("EXC_BREAKPOINT") => ExceptionClass::Breakpoint,
        Some("EXC_CRASH") => ExceptionClass::Abort,
        Some("EXC_RESOURCE") => ExceptionClass::Resource,
        Some("EXC_GUARD") => ExceptionClass::Guard,
        _ => ExceptionClass::Unknown,
    };
    let mut crash = SafeCrash::empty(lifetime.build, lifetime.component, CrashKind::NativeException, class);
    crash.thread = thread_name(&raw);
    for (slot, frame) in crash
        .frames
        .iter_mut()
        .flatten()
        .zip(project_frames(&raw, manifest, lifetime.image)?)
    {
        *slot = Some(frame);
    }
    attach_objc(&mut crash, &raw, lifetime, manifest, at, throws);
    Some((crash, at))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThrowRecord {
    schema: u16,
    fatal: u8,
    sequence: u64,
    pid: u32,
    thread: u64,
    unix_seconds: u64,
    name: ExceptionName,
    frames: Vec<ThrowFrame>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThrowFrame {
    uuid: String,
    offset: u64,
}
fn attach_objc(crash: &mut SafeCrash, raw: &Value, lifetime: Lifetime, manifest: &Manifest, at: u64, bytes: &[u8]) {
    // A throw alone is never a fatal candidate. It needs an attributable OS
    // fatal report on the same thread/process within the immediate fatal time
    // window, and proof that the exception was not caught: the OS report's own
    // throw stack, or the SIGABRT marker for an exception that died in Rust.
    // By SIGABRT an ordinary uncaught NSException has already been counted as
    // caught by the C++ runtime, so the marker misses it (macOS 26).
    if crash.exception_class != ExceptionClass::Abort
        || raw.pointer("/exception/signal").and_then(Value::as_str) != Some("SIGABRT")
        || bytes.len() > 128 * 1024
    {
        return;
    }
    let Some(images) = raw.get("usedImages").and_then(Value::as_array) else {
        return;
    };
    let uncaught = raw
        .get("lastExceptionBacktrace")
        .and_then(Value::as_array)
        .filter(|trace| !trace.is_empty());
    let thread = faulting_thread(raw).and_then(|thread| thread.get("id")?.as_u64());
    let latest = bytes
        .split(|b| *b == b'\n')
        .filter(|line| line.len() <= 16384)
        .filter_map(|line| serde_json::from_slice::<ThrowRecord>(line).ok())
        .filter(|record| {
            record.schema == 1
                && record.pid == lifetime.pid
                && Some(record.thread) == thread
                && record.unix_seconds >= lifetime.armed_at
                && record.unix_seconds <= at
                && at - record.unix_seconds <= 5
                && record.frames.len() <= 64
        })
        .max_by_key(|record| record.sequence);
    let record = latest.filter(|record| record.fatal == 1 || uncaught.is_some());
    let (name, frames) = match (uncaught, record) {
        // The File Provider extension keeps no records, so its exceptions have a
        // stack but no name.
        (Some(trace), record) => (
            record.map_or(ExceptionName::identify("other"), |record| record.name),
            project_throw(images, trace, manifest, lifetime.image),
        ),
        (None, Some(record)) => (
            record.name,
            project_record(images, record.frames, manifest, lifetime.image),
        ),
        (None, None) => return,
    };
    let mut thrown = ObjcException {
        name,
        frames: [[None; 32]; 2],
    };
    for (slot, frame) in thrown.frames.iter_mut().flatten().zip(frames) {
        *slot = Some(frame);
    }
    crash.objc_exception = Some(thrown);
}
fn project_record(images: &[Value], frames: Vec<ThrowFrame>, manifest: &Manifest, preferred: ImageSlot) -> Vec<Frame> {
    frames
        .into_iter()
        .skip(1)
        .filter_map(|frame| {
            if frame.uuid.len() != 32 || !frame.uuid.is_ascii() {
                return None;
            }
            let mut id = [0; 16];
            for (i, byte) in id.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&frame.uuid[i * 2..i * 2 + 2], 16).ok()?;
            }
            let image = images
                .iter()
                .find(|i| i.get("uuid").and_then(Value::as_str).and_then(debug_id) == Some(id))?;
            project_location(image, call_site(image, frame.offset)?, manifest, preferred)
        })
        .collect()
}
/// The throw itself is `objc_exception_throw` in libobjc; the frames in front of
/// it are the runtime's hook and ours.
fn project_throw(images: &[Value], trace: &[Value], manifest: &Manifest, preferred: ImageSlot) -> Vec<Frame> {
    let start = trace
        .iter()
        .position(|frame| {
            frame_image(frame, images)
                .and_then(|image| image.get("name"))
                .and_then(Value::as_str)
                == Some("libobjc.A.dylib")
        })
        .unwrap_or(0);
    trace[start..]
        .iter()
        .filter_map(|frame| {
            let image = frame_image(frame, images)?;
            let offset = call_site(image, frame.get("imageOffset")?.as_u64()?)?;
            project_location(image, offset, manifest, preferred)
        })
        .take(64)
        .collect()
}
fn faulting_thread(raw: &Value) -> Option<&Value> {
    let index = raw.get("faultingThread")?.as_u64()?;
    raw.get("threads")?.as_array()?.get(usize::try_from(index).ok()?)
}
/// The crashed thread's name in an `.ips` report.
pub fn thread_name(raw: &Value) -> Option<ThreadName> {
    let thread = faulting_thread(raw)?;
    if thread.get("queue").and_then(Value::as_str) == Some("com.apple.main-thread") {
        return Some(ThreadName::identify("main"));
    }
    Some(ThreadName::identify(thread.get("name")?.as_str()?))
}
/// macOS marks the memory region of the faulting address with an arrow.
fn hit_stack_guard(raw: &Value) -> bool {
    raw.get("vmRegionInfo").and_then(Value::as_str).is_some_and(|regions| {
        regions
            .lines()
            .filter_map(|line| line.strip_prefix("--->"))
            .any(|region| region.trim_start().starts_with("STACK GUARD"))
    })
}
fn frame_image<'a>(frame: &Value, images: &'a [Value]) -> Option<&'a Value> {
    images.get(usize::try_from(frame.get("imageIndex")?.as_u64()?).ok()?)
}
/// Every frame but the faulting one holds a return address. Apply Sentry
/// symbolic's architecture rule BEFORE dropping any frame, or the first
/// retained caller becomes a false PC. Unknown architectures are never guessed.
fn call_site(image: &Value, offset: u64) -> Option<u64> {
    match image.get("arch")?.as_str()? {
        "arm64" | "arm64e" => (offset & !3).checked_sub(4),
        "x86_64" | "x86_64h" => offset.checked_sub(1),
        _ => None,
    }
}
fn project_location(image: &Value, offset: u64, manifest: &Manifest, preferred: ImageSlot) -> Option<Frame> {
    if let Some(id) = image.get("uuid").and_then(Value::as_str).and_then(debug_id)
        && let Some(shipped) = manifest.image(id, preferred)
    {
        return (offset < shipped.text_size).then_some(Frame::Native {
            image: shipped.slot,
            offset,
            debug_id: id,
            debug_age: 0,
            code_id: None,
            image_size: shipped.text_size,
        });
    }
    let name = image
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| path.starts_with("/System/") || path.starts_with("/usr/lib/"))
        .and_then(|path| path.rsplit('/').next())
        .unwrap_or("other");
    Some(Frame::system(SystemModule::identify(name), offset))
}
/// Shared projection for attributable upload and local diagnostic views.
pub fn project_frames(raw: &Value, manifest: &Manifest, preferred: ImageSlot) -> Option<Vec<Frame>> {
    let images = raw.get("usedImages")?.as_array()?;
    if images.len() > 4096 {
        return None;
    }
    let frames = faulting_thread(raw)?.get("frames")?.as_array()?;
    Some(
        frames
            .iter()
            .enumerate()
            .filter_map(|(position, frame)| {
                let image = frame_image(frame, images)?;
                let offset = frame.get("imageOffset")?.as_u64()?;
                let offset = if position == 0 {
                    offset
                } else {
                    call_site(image, offset)?
                };
                project_location(image, offset, manifest, preferred)
            })
            .take(64)
            .collect(),
    )
}
/// Bounded scan only in the presence of a previously armed lifetime. No startup
/// backfill or OS-owned file deletion; all attribution checks precede projection.
pub fn recover(
    directory: &Path,
    lifetime: Lifetime,
    consent: ReportConsent,
    manifest: &Manifest,
    now: u64,
) -> Option<(SafeCrash, u64)> {
    recover_with_objc(directory, lifetime, consent, manifest, now, None)
}
/// Add a grant-armed throw snapshot to an already attributable fatal OS report.
pub fn recover_with_objc(
    directory: &Path,
    lifetime: Lifetime,
    consent: ReportConsent,
    manifest: &Manifest,
    now: u64,
    throw_path: Option<&Path>,
) -> Option<(SafeCrash, u64)> {
    if !consent.granted() || lifetime.generation != consent.generation {
        return None;
    }
    let mut throws = Vec::new();
    if let Some(path) = throw_path
        && let Ok(file) = std::fs::File::open(path)
    {
        let _ = file.take(128 * 1024 + 1).read_to_end(&mut throws);
    }
    let entries = std::fs::read_dir(directory).ok()?;
    for entry in entries.take(1024).flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|s| s != "ips") {
            continue;
        }
        let metadata = entry.metadata().ok()?;
        if metadata.len() > 8 * 1024 * 1024 || !metadata.is_file() {
            continue;
        }
        let modified = metadata
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs();
        if modified < lifetime.armed_at {
            continue;
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(8 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if let Some(c) = extract_with_objc(&bytes, lifetime, consent, manifest, now, &throws) {
            return Some(c);
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caller_addresses_are_normalized_before_filtering_system_frames() {
        let manifest = Manifest {
            version: AppVersion {
                major: 1,
                minor: 0,
                patch: 0,
                build: 1,
            },
            images: vec![oink_telemetry::capture::Image {
                slot: ImageSlot::Agent,
                debug_id: [1; 16],
                debug_age: 0,
                code_id: None,
                text_size: 4096,
            }],
        };
        for (arch, expected) in [("arm64", 20), ("x86_64", 23)] {
            let raw = serde_json::json!({"usedImages":[
                {"uuid":"02020202-0202-0202-0202-020202020202", "arch":arch, "path":"/usr/lib/libobjc.A.dylib"},
                {"uuid":"01010101-0101-0101-0101-010101010101", "arch":arch}],
                "faultingThread":0,"threads":[{"frames":[
                    {"imageIndex":0,"imageOffset":24},
                    {"imageIndex":1,"imageOffset":24},
                    {"imageIndex":1,"imageOffset":4096}]}]});
            let frames = project_frames(&raw, &manifest, ImageSlot::Agent).unwrap();
            assert_eq!(frames[0], Frame::system(SystemModule::identify("libobjc.A.dylib"), 24));
            assert!(matches!(frames[1], Frame::Native{offset,..} if offset == expected));
            assert_eq!(frames.len(), 3, "normalize before checking image extent too");
            let mut context = raw;
            context["threads"][0]["frames"] = serde_json::json!([{ "imageIndex":1, "imageOffset":24 }]);
            assert!(matches!(
                project_frames(&context, &manifest, ImageSlot::Agent).unwrap()[0],
                Frame::Native { offset: 24, .. }
            ));
        }
    }
    #[test]
    fn a_worker_thread_overflow_is_not_an_ordinary_bad_access() {
        let mut raw = serde_json::json!({"vmRegionInfo":"0x16ca4bff8 is in 0x169248000-0x16ca4c000\n      REGION TYPE\n      MALLOC metadata  12e600000-12e604000\n--->  STACK GUARD  169248000-16ca4c000\n      Stack  16ca4c000-16d248000"});
        assert!(hit_stack_guard(&raw));
        raw["vmRegionInfo"] = "0x0 is not in any region\n--->  \n      STACK GUARD  169248000-16ca4c000".into();
        assert!(!hit_stack_guard(&raw));
    }
    #[test]
    fn executable_identity_comes_from_the_image_and_rejects_ambiguous_commands() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut bytes = vec![0u8; 56];
        bytes[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        bytes[16..20].copy_from_slice(&1u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&24u32.to_le_bytes());
        bytes[32..36].copy_from_slice(&0x1bu32.to_le_bytes());
        bytes[36..40].copy_from_slice(&24u32.to_le_bytes());
        bytes[40..56].fill(7);
        std::fs::write(file.path(), &bytes).unwrap();
        assert_eq!(executable_uuid(file.path()), Some([7; 16]));
        bytes[16..20].copy_from_slice(&2u32.to_le_bytes());
        bytes[20..24].copy_from_slice(&48u32.to_le_bytes());
        bytes.extend_from_within(32..56);
        std::fs::write(file.path(), &bytes).unwrap();
        assert_eq!(executable_uuid(file.path()), None);
        bytes[20..24].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(file.path(), &bytes).unwrap();
        assert_eq!(executable_uuid(file.path()), None);
    }
    #[test]
    fn exact_lifetime_grant_build_and_only_shipped_frames() {
        let manifest = Manifest {
            version: AppVersion {
                major: 1,
                minor: 0,
                patch: 0,
                build: 1,
            },
            images: vec![oink_telemetry::capture::Image {
                slot: ImageSlot::Agent,
                debug_id: [1; 16],
                debug_age: 0,
                code_id: None,
                text_size: 4096,
            }],
        };
        let launched = timestamp("2026-10-15T00:00:00Z").unwrap();
        let lifetime = Lifetime {
            schema: 1,
            pid: 42,
            launched_at: launched,
            armed_at: launched + 1,
            generation: 1,
            component: Component::Agent,
            image: ImageSlot::Agent,
            debug_id: [1; 16],
            build: BuildContext {
                app_version: manifest.version,
                os_version_class: OsVersionClass::MacOSMajor(14),
            },
        };
        let consent = ReportConsent {
            choice: Choice::Granted,
            policy_version: 3,
            generation: 1,
        };
        let raw=br#"{"pid":42,"procLaunch":"2026-10-15T00:00:00Z","captureTime":"2026-10-15T00:01:00Z","procPath":"poison-path","exception":{"type":"EXC_BAD_ACCESS","reason":"poison-content"},"usedImages":[{"uuid":"01010101-0101-0101-0101-010101010101","path":"poison-image"},{"uuid":"02020202-0202-0202-0202-020202020202","arch":"arm64","path":"/poison/AppKit"}],"faultingThread":0,"threads":[{"name":"poison-name","frames":[{"imageIndex":0,"imageOffset":24,"symbol":"poison-symbol"},{"imageIndex":1,"imageOffset":40}]}]}"#;
        let (crash, _) = extract(raw, lifetime, consent, &manifest, launched + 120).unwrap();
        assert_eq!(crash.frames().count(), 2);
        assert_eq!(
            crash.frames().nth(1),
            Some(&Frame::system(SystemModule::identify("other"), 0))
        );
        assert_eq!(crash.thread.as_ref().map(ThreadName::as_str), Some("other"));
        assert!(!serde_json::to_string(&crash).unwrap().contains("poison"));
        for bad in [
            Lifetime { schema: 2, ..lifetime },
            Lifetime { pid: 43, ..lifetime },
            Lifetime {
                launched_at: launched - 1,
                ..lifetime
            },
            Lifetime {
                armed_at: launched + 61,
                ..lifetime
            },
            Lifetime {
                generation: 0,
                ..lifetime
            },
            Lifetime {
                debug_id: [2; 16],
                ..lifetime
            },
        ] {
            assert!(extract(raw, bad, consent, &manifest, launched + 120).is_none());
        }
        assert!(extract(raw, lifetime, ReportConsent::default(), &manifest, launched + 120).is_none());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod native_tests {
    use super::*;
    #[test]
    fn extension_signal_capsule_subprocess_is_bounded_and_grant_armed() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("capture-fixture");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/file-provider");
        assert!(
            std::process::Command::new("xcrun")
                .args(["clang", "-std=c11", "-O2"])
                .arg(root.join("CrashCapture.c"))
                .arg(root.join("ReportCaptureTests.c"))
                .arg("-o")
                .arg(&executable)
                .status()
                .unwrap()
                .success()
        );
        let path = dir.path().join("capsule");
        let version = AppVersion {
            major: 1,
            minor: 0,
            patch: 0,
            build: 1,
        };
        let manifest = Manifest {
            version,
            images: vec![],
        };
        let consent = ReportConsent {
            choice: Choice::Granted,
            policy_version: 3,
            generation: 1,
        };
        assert!(
            !std::process::Command::new(&executable)
                .arg(&path)
                .arg("1")
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 128);
        let (crash, _) = crate::capsule::recover(&path, consent, &manifest, OsVersionClass::Unknown, now()).unwrap();
        assert_eq!(crash.component, Component::FileProvider);
        assert_eq!(crash.exception_code, Some(libc::SIGABRT as u32));
        assert!(crash.objc_exception.is_none());
        assert!(
            !std::process::Command::new(&executable)
                .arg(&path)
                .arg("named")
                .status()
                .unwrap()
                .success()
        );
        let (crash, _) = crate::capsule::recover(&path, consent, &manifest, OsVersionClass::Unknown, now()).unwrap();
        assert_eq!(
            crash.objc_exception.as_ref().map(|thrown| thrown.name.as_str()),
            Some("NSInvalidUnarchiveOperationException")
        );
        assert!(Report::SafeCrash(crash).validate().is_ok());
        assert!(
            !std::process::Command::new(&executable)
                .arg(&path)
                .arg("0")
                .status()
                .unwrap()
                .success()
        );
        assert!(crate::capsule::recover(&path, consent, &manifest, OsVersionClass::Unknown, now()).is_none());
    }
}
