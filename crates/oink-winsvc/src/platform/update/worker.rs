use super::super::{Handle, check, security, token, wide};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use oink_update::{
    catalog::{self, Check, Expected, Kind},
    feed::{self, Channel},
    fetch,
    transaction::{self, InstallOutcome, Journal, Platform, Stage},
    trust::{LocalRoots, Roots},
};
use sha2::{Digest, Sha256};
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{
        Diagnostics::ToolHelp::*, JobObjects::*, Registry::*, RemoteDesktop::*, Services::*, SystemInformation::*,
        Threading::*,
    },
};

/// Keep the journal's stable error codes while recording the failing condition.
trait Step<T> {
    fn step(self, condition: &'static str) -> Result<T, Error>;
}
impl<T> Step<T> for Result<T, Error> {
    fn step(self, condition: &'static str) -> Result<T, Error> {
        self.inspect_err(|error| {
            // Other processes routinely probe the held maintenance lock while
            // a healthy worker is publishing records. Busy is not a failure.
            if *error != Error::Busy {
                tracing::error!(condition, %error, "update step failed");
            }
        })
    }
}

fn storage_error<E: std::fmt::Display>(condition: &'static str) -> impl FnOnce(E) -> Error {
    move |error| {
        tracing::error!(condition, %error, "update storage operation failed");
        Error::Storage
    }
}

fn transaction_error(condition: &'static str) -> impl FnOnce(std::io::Error) -> Error {
    move |error| {
        tracing::error!(condition, %error, "update transaction operation failed");
        Error::Transaction
    }
}

fn json<T: Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|_| Error::Metadata)
}
fn write_plan(plan: &Plan) -> Result<(), Error> {
    protected::write(
        &transaction_dir(&plan.transaction)
            .step("resolve worker plan directory")?
            .join("plan.json"),
        &json(plan)?,
    )
    .step("publish worker plan")
}
fn system_dir() -> Result<PathBuf, Error> {
    let mut buf = [0u16; 32768];
    // SAFETY: correctly sized writable buffer for the OS-owned system path.
    let length = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if length == 0 || length >= buf.len() {
        tracing::error!(error = %std::io::Error::last_os_error(), "get Windows system directory failed");
        return Err(Error::Storage);
    }
    Ok(PathBuf::from(
        String::from_utf16(&buf[..length]).map_err(storage_error("decode Windows system directory"))?,
    ))
}
fn command(binary: &'static str) -> Result<Command, Error> {
    let directory = system_dir()?;
    let mut command = Command::new(directory.join(binary));
    command
        .env_clear()
        .envs(system_environment()?)
        .current_dir(protected::maintenance().map_err(storage_error("resolve maintenance directory"))?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}
fn msi_arguments(operation: &str, target: &std::ffi::OsStr, log: &Path) -> Vec<std::ffi::OsString> {
    [
        std::ffi::OsStr::new(operation),
        target,
        std::ffi::OsStr::new("/qn"),
        std::ffi::OsStr::new("/norestart"),
        std::ffi::OsStr::new("/L*v!"),
        log.as_os_str(),
    ]
    .into_iter()
    .map(std::ffi::OsStr::to_owned)
    .collect()
}
// Same contract as build-support/identity.py::artifact_stem. Never use a URL,
// the dropped file's basename, or Windows Installer metadata as a path.
fn release_name(version: &str) -> Result<String, Error> {
    if version.is_empty()
        || !version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    {
        return Err(Error::Metadata);
    }
    let name = format!("Oink-{version}-windows-x64.msi");
    if name.len() > 255 {
        return Err(Error::Metadata);
    }
    Ok(name)
}

fn cached_msi(release: &feed::Release) -> Result<PathBuf, Error> {
    Ok(cache(release.build)?.join(release_name(&release.version)?))
}

fn register_source(path: &Path, mut set: impl FnMut(&str, &str) -> Result<(), Error>) -> Result<(), Error> {
    let parent = path.parent().and_then(Path::to_str).ok_or(Error::Storage)?;
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(Error::Storage)?;
    // LastUsedSource also registers the directory. Switch the lookup key last.
    set("LastUsedSource", &format!("{parent}\\"))?;
    set("PackageName", name)
}

fn bind_source(product: &str, path: &Path) -> Result<(), Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
    register_source(path, |key, value| {
        let flags = if key == "LastUsedSource" {
            MSISOURCETYPE_NETWORK as u32
        } else {
            0
        };
        // SAFETY: machine product, null user SID, and live NUL-terminated strings.
        // Source is pinned and authenticated by the caller. No Installer registry edits.
        let code = unsafe {
            MsiSourceListSetInfoW(
                wide(product).as_ptr(),
                ptr::null(),
                MSIINSTALLCONTEXT_MACHINE,
                MSICODE_PRODUCT as u32 | flags,
                wide(key).as_ptr(),
                wide(value).as_ptr(),
            )
        };
        if code != ERROR_SUCCESS {
            tracing::error!(code, key, "cannot register verified MSI source");
            return Err(Error::InstallationRegistration);
        }
        Ok(())
    })?;
    let registered = registered_package_name(product)?;
    if path.file_name() != Some(std::ffi::OsStr::new(&registered)) {
        return Err(Error::InstallationRegistration);
    }
    Ok(())
}
fn registered_package_name(product: &str) -> Result<String, Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
    let mut buffer = [0u16; 256];
    let mut length = buffer.len() as u32;
    // SAFETY: machine ProductCode, null user SID and bounded UTF-16 output.
    let code = unsafe {
        MsiSourceListGetInfoW(
            wide(product).as_ptr(),
            ptr::null(),
            MSIINSTALLCONTEXT_MACHINE,
            MSICODE_PRODUCT as u32,
            wide("PackageName").as_ptr(),
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if code != 0 || length as usize >= buffer.len() {
        return Err(Error::Metadata);
    }
    String::from_utf16(&buffer[..length as usize]).map_err(|_| Error::Metadata)
}
#[derive(Debug, PartialEq, Eq)]
enum RestorePackage {
    RepairInPlace,
    ReplaceProduct,
}
fn restore_package(previous: &str, candidate: &str, available: bool) -> Result<RestorePackage, Error> {
    if !available {
        return Err(Error::RepairRequired);
    }
    Ok(if previous == candidate {
        RestorePackage::RepairInPlace
    } else {
        RestorePackage::ReplaceProduct
    })
}
fn run_command(mut command: Command) -> Result<u32, Error> {
    // Keep the package and ancestor locks on our caller's stack until the MSI
    // engine exits. Timing out and dropping them leaves an in-flight install
    // using an unpinned path. A stalled engine stays pending; never kill it.
    command
        .status()
        .map_err(transaction_error("spawn or wait for installer command"))?
        .code()
        .map(|n| n as u32)
        .ok_or(Error::Transaction)
        .step("installer process did not report an exit code")
}
pub(super) fn windows_build() -> Result<u32, Error> {
    let mut value = [0u16; 32];
    let mut bytes = size_of_val(&value) as u32;
    // SAFETY: fixed OS version value, read-only REG_SZ query into bounded buffer.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").as_ptr(),
            wide("CurrentBuildNumber").as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if code != 0 {
        return Err(Error::OsUnsupported);
    }
    let n = value.iter().position(|c| *c == 0).ok_or(Error::Metadata)?;
    String::from_utf16(&value[..n])
        .map_err(|_| Error::Metadata)?
        .parse()
        .map_err(|_| Error::Metadata)
}
fn read_registration_value(name: &str) -> Result<String, u32> {
    let mut value = [0u16; 64];
    let mut bytes = size_of_val(&value) as u32;
    // SAFETY: fixed, read-only product registry record written by MSI.
    let code = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(r"Software\Oink").as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if code != 0 {
        return Err(code);
    }
    let length = value.iter().position(|c| *c == 0).ok_or(ERROR_INVALID_DATA)?;
    String::from_utf16(&value[..length]).map_err(|_| ERROR_INVALID_DATA)
}

fn installed_product_code() -> Result<String, Error> {
    read_registration_value("ProductCode").map_err(|code| {
        tracing::error!(code, "read HKLM Oink ProductCode failed");
        if code == ERROR_INVALID_DATA {
            Error::Metadata
        } else {
            Error::Storage
        }
    })
}

pub(super) fn require_registration() -> Result<(), Error> {
    require_machine_registration(
        read_registration_value("ProductCode"),
        read_registration_value("UninstallProductCode").ok().as_deref(),
        consistent_machine_product_state,
    )
}

fn require_machine_registration(
    product: Result<String, u32>,
    uninstalling: Option<&str>,
    query: impl FnOnce(&str) -> Result<Option<String>, Error>,
) -> Result<(), Error> {
    let product = product.map_err(|code| match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_DATA | ERROR_UNSUPPORTED_TYPE | ERROR_MORE_DATA => {
            Error::InstallationRegistration
        }
        _ => {
            tracing::error!(code, "read HKLM Oink ProductCode for installation preflight failed");
            Error::Storage
        }
    })?;
    let guid = product.as_bytes();
    if guid.len() != 38
        || guid[0] != b'{'
        || guid[37] != b'}'
        || !guid[1..37].iter().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(Error::InstallationRegistration);
    }
    if uninstalling.is_some_and(|marker| marker.eq_ignore_ascii_case(&product)) {
        return Err(Error::UninstallInterrupted);
    }
    // Live, read-only MSI state. Win10 22H2 can unpublish an interrupted
    // removal while its SCM entry and installed files remain. A receipt or
    // preserved ProductCode by itself cannot prove that the MSI is installed.
    match query(&product)?.as_deref() {
        Some("5") => Ok(()),
        None | Some("1") => Err(Error::InstallationRegistration),
        _ => Err(Error::Transaction),
    }
}
fn cache(build: u64) -> Result<PathBuf, Error> {
    Ok(protected::maintenance()
        .map_err(storage_error("resolve maintenance directory"))?
        .join("cache")
        .join(build.to_string()))
}
// A protected local plan is authorized by the elevated installed CLI, not by
// the feed enablement gate. Keep distinct types so its pins cannot authenticate
// a feed manifest. In-house packages intentionally disable automatic updates.
#[derive(Debug)]
pub(super) enum PackageTrust {
    Feed(Roots),
    Local(LocalRoots),
}
impl PackageTrust {
    fn compiled(local: bool) -> Result<Self, Error> {
        if local {
            oink_update::trust::local_packages().map(Self::Local)
        } else {
            oink_update::trust::compiled().map(Self::Feed)
        }
    }
    fn pins(&self) -> &[String] {
        match self {
            Self::Feed(roots) => &roots.signer_spki_sha256,
            Self::Local(roots) => &roots.signer_spki_sha256,
        }
    }
    fn feed(&self) -> Result<feed::Trust<'_>, Error> {
        match self {
            Self::Feed(roots) => Ok(roots.feed()),
            Self::Local(_) => Err(Error::Policy),
        }
    }
}
fn match_media(size: Option<u64>, hash: &str, expected: u64, digest: &str) -> Result<(), Error> {
    if expected == 0 || expected > feed::MAX_PACKAGE || size != Some(expected) || hash != digest {
        return Err(Error::RollbackUnavailable);
    }
    Ok(())
}

fn match_rollback(installed: &msi::Inventory, package: &msi::Inventory) -> Result<(), Error> {
    if package.build != installed.build
        || package.product_code != installed.product_code
        || package.hashes != installed.hashes
    {
        return Err(Error::RollbackUnavailable);
    }
    Ok(())
}

fn rollback_error(error: Error) -> Error {
    tracing::warn!(%error, "cannot verify the previous installer for local rollback");
    Error::RollbackUnavailable
}

pub(super) fn prepare_package(
    candidate: feed::Release,
    previous: Option<feed::Release>,
    envelope: &[u8],
    channel: Channel,
    roots: &PackageTrust,
    local: bool,
    current: impl Fn() -> Result<(), Error>,
) -> Result<PreparedPackage, Error> {
    if local != matches!(roots, PackageTrust::Local(_)) {
        return Err(Error::Policy);
    }
    protected::system().map_err(|_| Error::Policy)?;
    let _lock = protected::lock().step("acquire exclusive maintenance lock")?;
    if super::read_journal()?.is_some() {
        return Err(Error::Busy);
    }
    require_registration().step("verify Windows Installer registration before preparing an update")?;
    service(0).step("verify OinkInput before preparing an update")?;
    let receipt = installed().step("read installed.json receipt")?;
    let machine = policy().step("read protected machine policy")?;
    let floor = if local {
        receipt.build
    } else {
        receipt.build.max(machine.successful_build)
    };
    if candidate.build < floor || (!local && candidate.build == floor) {
        return Err(Error::Replay);
    }
    if local {
        msi::local_metadata(
            &protected::maintenance()
                .map_err(storage_error("resolve maintenance directory"))?
                .join("downloads/candidate.msi"),
            candidate.package.length,
            candidate.package.sha256.clone(),
        )?
        .validate(&receipt.version, receipt.build, "x64")?;
    } else {
        feed::verify_version(&candidate.version, &receipt.version)?;
    }
    let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
    for name in ["transactions", "cache"] {
        protected::directory(&maintenance.join(name))
            .map_err(storage_error("create protected cache or transactions directory"))?;
    }
    let previous_directory = cache(receipt.build)?;
    protected::directory(&previous_directory).map_err(storage_error("open previous-build cache directory"))?;
    // A manual install may never have passed through the updater. An exact
    // same-build repair can supply its own rollback source after inspection.
    let same_build = local && candidate.build == receipt.build;
    let previous = match previous {
        _ if same_build => candidate.clone(),
        Some(previous) => previous,
        None if local => feed::strict_json(
            &protected::read(&previous_directory.join("release.json"), 65536).map_err(rollback_error)?,
        )
        .map_err(rollback_error)?,
        None => feed::strict_json(
            &protected::read(&previous_directory.join("release.json"), 65536).step("read previous release metadata")?,
        )?,
    };
    if previous.build != receipt.build || previous.version != receipt.version {
        return Err(if local {
            Error::RollbackUnavailable
        } else {
            Error::Policy
        });
    }
    let previous_msi = cached_msi(&previous)?;
    if !local && !previous_msi.exists() && !previous.package.url.is_empty() {
        // The UI still offers Cancel while verifying. A rollback MSI fetched
        // here belongs to the same download as the candidate.
        current()?;
        let bytes = fetch::get_until(&previous.package.url, previous.package.length, true, &mut |_, _| {
            current().is_ok()
        })?;
        current()?;
        feed::verify_package(&bytes, &previous.package, &roots.feed()?)?;
        current()?;
        protected::write(&previous_msi, &bytes).step("write verified previous MSI to cache")?;
        protected::write(&previous_directory.join("release.json"), &json(&previous)?)
            .step("write previous release metadata")?;
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(storage_error("generate transaction identifier"))?;
    let tx = feed::hex(&random);
    let directory = transaction_dir(&tx).step("resolve the staging transaction directory")?;
    protected::directory(&directory).map_err(storage_error("create transaction directory"))?;
    let download = maintenance.join("downloads/candidate.msi");
    let _download = protected::pin(&download).map_err(storage_error("pin downloaded MSI"))?;
    let candidate_bytes = protected::read(&download, feed::MAX_PACKAGE).step("read downloaded candidate MSI")?;
    if feed::hex(&Sha256::digest(&candidate_bytes)) != candidate.package.sha256 {
        return Err(Error::Signature);
    }
    protected::write(&directory.join("manifest.json"), envelope).step("write candidate manifest")?;
    let candidate_inventory = msi::inspect(&download, &directory.join("candidate-check"), roots.pins(), &candidate)?;
    let previous_inventory =
        cached_inventory(&receipt).map_err(|error| if local { rollback_error(error) } else { error })?;
    // Inspection binds the version to the MSI receipt. Stage the sole install
    // source at its retained location, never in the disposable transaction.
    if same_build {
        match_rollback(&previous_inventory, &candidate_inventory)?;
    }
    let candidate_msi = cached_msi(&candidate)?;
    protected::directory(&cache(candidate.build)?).map_err(storage_error("open candidate cache"))?;
    protected::write(&candidate_msi, &candidate_bytes).step("stage verified release MSI")?;
    let rollback_pin = if local {
        if same_build {
            cache_verified_metadata(&previous_directory, &candidate, &candidate_inventory, protected::write)
                .map_err(rollback_error)?;
        }
        let pin = protected::pin(&previous_msi).map_err(|_| Error::RollbackUnavailable)?;
        match_media(
            previous_msi.metadata().ok().map(|meta| meta.len()),
            &protected::hash(&previous_msi).map_err(rollback_error)?,
            previous.package.length,
            &previous.package.sha256,
        )?;
        if !same_build {
            let inventory = msi::inspect(
                &previous_msi,
                &directory.join("rollback-check"),
                roots.pins(),
                &previous,
            )
            .map_err(rollback_error)?;
            match_rollback(&previous_inventory, &inventory)?;
        }
        Some(pin)
    } else {
        None
    };
    let rollback_package = rollback_pin.is_some() || previous_msi.exists();
    let root = protected::root().map_err(storage_error("resolve installed Oink directory"))?;
    let source = root.join("oink-update-worker.exe");
    signature::verify(&source, roots.pins())?;
    let worker = directory.join("worker.exe");
    let bytes = protected::read(&source, 64 * 1024 * 1024).step("read installed update worker executable")?;
    protected::write(&worker, &bytes).step("stage copied update worker")?;
    signature::verify(&worker, roots.pins())?;
    let mut free = 0;
    // SAFETY: fixed protected installation volume; query-only space check before stopping.
    check(unsafe {
        GetDiskFreeSpaceExW(
            wide(
                root.to_str()
                    .ok_or(Error::Storage)
                    .step("installation directory is not valid Unicode")?,
            )
            .as_ptr(),
            &mut free,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    })
    .map_err(storage_error("query installation volume free space"))?;
    if free < feed::MAX_UNPACKED * 2 + candidate.package.length + previous.package.length {
        tracing::error!("insufficient free disk space for both update packages");
        return Err(Error::Storage);
    }
    let candidate_pin = protected::pin(&candidate_msi).map_err(storage_error("pin staged candidate MSI"))?;
    Ok(PreparedPackage {
        transaction: tx,
        local,
        channel,
        rollback_package,
        candidate,
        previous,
        candidate_inventory,
        previous_inventory,
        worker_sha256: feed::hex(&Sha256::digest(&bytes)),
        _rollback_pin: rollback_pin,
        _candidate_pin: candidate_pin,
    })
}
pub(super) struct PreparedPackage {
    pub transaction: String,
    local: bool,
    channel: Channel,
    rollback_package: bool,
    candidate: feed::Release,
    previous: feed::Release,
    candidate_inventory: msi::Inventory,
    previous_inventory: msi::Inventory,
    worker_sha256: String,
    _rollback_pin: Option<protected::PinnedFile>,
    _candidate_pin: protected::PinnedFile,
}
fn cached_inventory(receipt: &msi::Receipt) -> Result<msi::Inventory, Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::INSTALLPROPERTY_VERSIONSTRING;

    // InstallFiles can leave a new receipt on disk while MSI still publishes
    // the old ProductCode. The service can run in that state after a power cut.
    // Bind the receipt to the exact machine registration before hashing files
    // or accepting a baseline under that build's cache directory.
    let product_code = installed_product_code()?;
    let version = machine_product_property::<32>(&product_code, INSTALLPROPERTY_VERSIONSTRING)?;
    check_baseline_version(receipt.build, version.as_deref())
        .step("match installed receipt build to machine MSI product version")?;
    let destination = cache(receipt.build)?;
    // ACL recovery discards the entire untrusted maintenance subtree. Recreate
    // the protected cache boundary before capturing the installed baseline.
    protected::directory(
        destination
            .parent()
            .ok_or(Error::Storage)
            .step("build cache is missing its parent directory")?,
    )
    .map_err(storage_error("validate or create cache directory"))?;
    protected::directory(&destination).map_err(storage_error("open build cache directory"))?;
    let source = destination.join(release_name(&receipt.version)?);
    let path = destination.join("inventory.json");
    if path
        .try_exists()
        .map_err(storage_error("check cached installation inventory"))?
    {
        let inventory = feed::strict_json(
            &protected::read(&path, feed::MAX_FEED as u64).step("read cached installation inventory")?,
        )
        .step("decode cached installation inventory")?;
        let reusable = reusable_baseline(&inventory, receipt.build, &product_code, || {
            Ok(source.try_exists()?
                || destination.join("package.msi").try_exists()?
                || destination.join("release.json").try_exists()?)
        })
        .step("match cached inventory to installed product")?;
        if reusable {
            return Ok(inventory);
        }
        tracing::info!(build = receipt.build, cached_product = %inventory.product_code, registered_product = %product_code,
            "replace inventory captured against an earlier MSI registration");
    }

    // A manual install has no committed package in the update cache. Capture
    // the installed files under the verified registration, including when an
    // older service wrote a capture-only inventory during a partial install.
    let inventory = msi::installed_inventory(receipt, product_code)
        .step("hash previous installed payload for rollback baseline")?;
    if inventory.product_code != installed_product_code()? || receipt.build != installed()?.build {
        return Err(Error::InstallationRegistration).step("recheck installation identity before publishing inventory");
    }
    protected::write(&path, &json(&inventory)?).step("publish cached installation inventory")?;
    Ok(inventory)
}

fn check_baseline_version(build: u64, version: Option<&str>) -> Result<(), Error> {
    if version != Some(msi::product_version(build).as_str()) {
        return Err(Error::InstallationRegistration);
    }
    Ok(())
}

fn reusable_baseline(
    inventory: &msi::Inventory,
    build: u64,
    product_code: &str,
    has_package_records: impl FnOnce() -> std::io::Result<bool>,
) -> Result<bool, Error> {
    if inventory.build != build || !msi::valid_product_code(&inventory.product_code) {
        return Err(Error::Metadata);
    }
    if inventory.product_code == product_code {
        return Ok(true);
    }
    // Once a verified MSI or release record is cached, its identity is bound
    // to the whole set of artifacts. Replacing its inventory alone is unsafe.
    if has_package_records().map_err(storage_error("check associated rollback package records"))? {
        return Err(Error::Metadata);
    }
    Ok(false)
}
pub(super) fn stage(prepared: &PreparedPackage, sessions: Vec<Session>) -> Result<String, Error> {
    protected::system().map_err(|_| Error::Policy)?;
    let lock = protected::lock().step("acquire exclusive maintenance lock")?;
    if super::read_journal()?.is_some() {
        return Err(Error::Busy);
    }
    require_registration().step("verify Windows Installer registration before publishing a transaction")?;
    service(0).step("verify OinkInput before publishing a transaction")?;
    let receipt = installed().step("read installed.json receipt")?;
    let machine = policy().step("read protected machine policy")?;
    if receipt.build != prepared.previous.build
        || prepared.candidate.build < receipt.build
        || (!prepared.local && prepared.candidate.build <= receipt.build.max(machine.successful_build))
        || (!prepared.local && machine.quarantine.contains(&prepared.candidate.build))
    {
        return Err(Error::Replay);
    }
    if prepared.local && installed_product_code()? != prepared.previous_inventory.product_code {
        return Err(Error::RollbackUnavailable);
    }
    let tx = prepared.transaction.clone();
    let directory = transaction_dir(&tx).step("resolve the staging transaction directory")?;
    let worker = directory.join("worker.exe");
    let mut plan = Plan {
        schema: 1,
        local: prepared.local,
        rollback_package: prepared.rollback_package,
        transaction: tx.clone(),
        channel: prepared.channel,
        candidate: prepared.candidate.clone(),
        previous: prepared.previous.clone(),
        candidate_inventory: prepared.candidate_inventory.clone(),
        previous_inventory: prepared.previous_inventory.clone(),
        sessions,
        reboot_marker_armed: false,
        lock_handle: "0000000000000000".into(),
        worker_pid: 0,
        worker_created_filetime: "0000000000000000".into(),
        worker_sha256: prepared.worker_sha256.clone(),
    };
    write_plan(&plan)?;
    let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
    let journal = Journal::new(
        tx.clone(),
        plan.previous.build,
        plan.candidate.build,
        plan.candidate.package.sha256.clone(),
    )?;
    protected::write(&maintenance.join("pending.json"), &json(&journal)?).step("publish initial pending journal")?;
    launch_worker(&worker, &tx, &lock, |pid, created, remote_lock| {
        plan.lock_handle = format!("{remote_lock:016x}");
        plan.worker_pid = pid;
        plan.worker_created_filetime = created;
        write_plan(&plan)
    })?;
    Ok(tx)
}

fn set_kill_on_close(job: &Handle, enabled: bool) -> Result<(), Error> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // MSI and relaunched applications have lifetimes independent of the worker.
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    if enabled {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    }
    // SAFETY: the private job has no other configured limits.
    check(unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            ptr::addr_of!(limits).cast(),
            size_of_val(&limits) as u32,
        )
    })
    .map_err(transaction_error("set worker handover job limits"))
}

fn launch_worker(
    worker: &Path,
    tx: &str,
    lock: &Handle,
    persist: impl FnOnce(u32, String, usize) -> Result<(), Error>,
) -> Result<Handle, Error> {
    // Attach at creation: assigning a job afterwards leaves a crash window in
    // which a suspended child can keep the inherited maintenance lock forever.
    // The job handle itself stays in the service. Disarm it only after resume:
    // the running worker must survive the service stopping during installation.
    // SAFETY: unnamed job with default security and a non-inheritable handle.
    let job = Handle::new(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) })
        .map_err(transaction_error("create worker handover job"))?;
    set_kill_on_close(&job, true)?;
    let (process, thread) = spawn_worker(worker, tx, &job)?;
    let start = || {
        // SAFETY: owned creation handle pins the child's identity.
        let pid = unsafe { GetProcessId(process.0) };
        if pid == 0 {
            tracing::error!(error = %std::io::Error::last_os_error(), "get suspended worker PID failed");
            return Err(Error::Transaction);
        }
        // A handle list limits only its own CreateProcess call. An inheritable
        // service lock could also escape into a concurrently spawned process,
        // keeping the file busy after the worker exits (Windows error 32).
        // Give the suspended worker a non-inheritable copy in its own table.
        let mut remote_lock = ptr::null_mut();
        // SAFETY: both processes and the source handle are pinned. Only the
        // worker owns the duplicate; record its value before resuming it.
        check(unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                lock.0,
                process.0,
                &mut remote_lock,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        })
        .map_err(transaction_error("duplicate maintenance lock into suspended worker"))?;
        persist(
            pid,
            format!(
                "{:016x}",
                protected::created(process.0).step("query creation time of worker or session process")?
            ),
            remote_lock as usize,
        )?;
        // SAFETY: the child's plan is durable before its primary thread runs.
        if unsafe { ResumeThread(thread.0) } == u32::MAX {
            tracing::error!(error = %std::io::Error::last_os_error(), "resume worker primary thread failed");
            return Err(Error::Transaction);
        }
        set_kill_on_close(&job, false)
    };
    let result = start();
    drop(job);
    if let Err(error) = result {
        // Closing the last job handle requests termination asynchronously. Wait
        // for the kernel to release the child's lock before reporting failure.
        // SAFETY: the creation handle remains owned throughout the wait.
        if unsafe { WaitForSingleObject(process.0, INFINITE) } != WAIT_OBJECT_0 {
            tracing::error!(error = %std::io::Error::last_os_error(), "wait for failed worker start to release lock failed");
            return Err(Error::Transaction);
        }
        return Err(error);
    }
    Ok(process)
}

fn spawn_worker(worker: &Path, tx: &str, job: &Handle) -> Result<(Handle, Handle), Error> {
    let app = wide(
        worker
            .to_str()
            .ok_or(Error::Storage)
            .step("worker image path is not valid Unicode")?,
    );
    let mut args = wide(&format!("\"{}\" {tx}", worker.display()));
    let mut environment = environment()?;
    let directory = wide(
        worker
            .parent()
            .and_then(Path::to_str)
            .ok_or(Error::Storage)
            .step("worker image directory is missing or invalid Unicode")?,
    );
    let mut length = 0usize;
    // SAFETY: first call obtains required attribute-list size; no output buffer yet.
    unsafe {
        InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut length);
    }
    let mut storage = vec![0usize; length.div_ceil(size_of::<usize>())];
    let list = storage.as_mut_ptr().cast();
    // SAFETY: aligned storage of returned size; initialized list lives through process creation.
    check(unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut length) })
        .map_err(storage_error("initialize suspended worker process attributes"))?;
    // SAFETY: assign membership without inheriting the job handle.
    if unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            ptr::addr_of!(job.0).cast(),
            size_of::<HANDLE>(),
            ptr::null_mut(),
            ptr::null(),
        )
    } == 0
    {
        tracing::error!(error = %std::io::Error::last_os_error(), "associate private job with worker at creation failed");
        // SAFETY: this list was initialized successfully.
        unsafe { DeleteProcThreadAttributeList(list) };
        return Err(Error::Storage);
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.lpAttributeList = list;
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: fixed signed old worker, validated hex argument, controlled environment,
    // no inherited handles. The SYSTEM creator's token is used unchanged.
    let created = unsafe {
        CreateProcessW(
            app.as_ptr(),
            args.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            0,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_mut_ptr().cast(),
            directory.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        )
    };
    let created = check(created).map_err(transaction_error("create suspended worker process"));
    // SAFETY: no process creation call retains this attribute buffer.
    unsafe {
        DeleteProcThreadAttributeList(list);
    }
    created?;
    // Successful CreateProcessW returns both owned handles.
    Ok((Handle(process.hProcess), Handle(process.hThread)))
}
fn environment() -> Result<Vec<u16>, Error> {
    use std::os::windows::ffi::OsStrExt;
    let mut value = Vec::new();
    for (key, path) in system_environment()? {
        value.extend(key.encode_utf16());
        value.push(u16::from(b'='));
        value.extend(path.as_os_str().encode_wide());
        value.push(0);
    }
    value.push(0);
    Ok(value)
}

fn system_environment() -> Result<[(&'static str, PathBuf); 3], Error> {
    let system = system_dir()?;
    let root = system
        .parent()
        .ok_or(Error::Storage)
        .step("system directory has no Windows root")?
        .to_owned();
    let Some(std::path::Component::Prefix(prefix)) = system.components().next() else {
        tracing::error!("Windows system directory has no drive");
        return Err(Error::Storage);
    };
    let drive = PathBuf::from(prefix.as_os_str());
    // The worker later calls CreateEnvironmentBlock(user, FALSE) to restart the
    // backend/UI. On Windows 11 26200 userenv still takes SystemDrive from its
    // caller: omitting it leaves ProfileList's %SystemDrive% paths unexpanded,
    // and SHGetKnownFolderPath then fails its default existence check. Merely
    // rebuilding the user's environment did not repair that missing seed.
    // Supply the OS-reported drive before userenv runs, also for MSI children;
    // keep the SYSTEM environment allow-listed, without inheriting user input.
    // https://learn.microsoft.com/windows/win32/api/userenv/nf-userenv-createenvironmentblock
    // https://learn.microsoft.com/windows/win32/api/shlobj_core/ne-shlobj_core-known_folder_flag
    Ok([("PATH", system), ("SystemDrive", drive), ("SystemRoot", root)])
}
struct Worker {
    plan: Plan,
    directory: PathBuf,
    roots: PackageTrust,
    // Drop the switching signal before releasing the exclusive maintenance lock.
    startup_gate: Option<std::fs::File>,
    lock: Handle,
    failure: Option<FailurePolicy>,
    canceled: bool,
    stage: Stage,
    previous_verified: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MsiAuthorization {
    schema: u32,
    product_code: String,
    package_sha256: String,
    remove_product_code: String,
    remove_package_sha256: String,
}
impl MsiAuthorization {
    fn matches_candidate(&self, product_code: &str, package_sha256: &str) -> bool {
        self.schema == 1 && self.product_code == product_code && self.package_sha256 == package_sha256
    }
}
pub(super) fn run() -> Result<(), Error> {
    protected::system().map_err(|_| Error::Policy)?;
    // Use the service's protected rolling log, also when the service is stopped.
    // Its shared writer serializes appends from the service and this process.
    super::super::logs::init(super::super::logs::Role::Service);
    let result = run_verified();
    super::super::logs::flush();
    result
}

fn run_verified() -> Result<(), Error> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [tx] = args.as_slice() else {
        return Err(Error::Policy);
    };
    let directory = transaction_dir(tx).step("resolve the worker transaction directory")?;
    // SAFETY: query this process's kernel image, never argv[0] or cwd.
    let image = security::image(unsafe { GetCurrentProcess() }).map_err(|_| Error::Policy)?;
    if !image
        .as_os_str()
        .eq_ignore_ascii_case(directory.join("worker.exe").as_os_str())
    {
        return Err(Error::Policy);
    }
    let Some((lock, mut journal)) = locked_pending(
        || worker_lock(&directory).step("acquire or verify worker maintenance lock"),
        super::read_journal,
        Some(tx),
    )?
    else {
        return Ok(());
    };
    let (_, plan) = read_worker_plan(&directory)?;
    validate_worker_plan(&plan, &journal)?;
    if protected::hash(&image).step("verify current worker image hash")? != plan.worker_sha256 {
        return Err(Error::Signature);
    }
    let roots = PackageTrust::compiled(plan.local)?;
    signature::verify(&image, roots.pins()).step("validate copied worker executable signature")?;
    let mut worker = Worker {
        plan,
        directory,
        roots,
        startup_gate: None,
        lock,
        failure: None,
        canceled: false,
        stage: journal.stage,
        previous_verified: false,
    };
    let result = transaction::execute(&mut worker, &mut journal).step("execute protected update transaction");
    tracing::info!(transaction = %tx, stage = ?journal.stage, failure = ?journal.failure, ?result, "update worker finished");
    result
}

fn locked_pending(
    acquire: impl FnOnce() -> Result<Handle, Error>,
    read_pending: impl FnOnce() -> Result<Option<Journal>, Error>,
    expected_transaction: Option<&str>,
) -> Result<Option<(Handle, Journal)>, Error> {
    let lock = acquire()?;
    // Use a fresh read after ownership passes. The predecessor may have
    // changed stages or deleted pending.json even if it had already started
    // this process through Task Scheduler. Such a process must never take
    // over another transaction.
    Ok(read_pending()?
        .filter(|journal| expected_transaction.is_none_or(|tx| journal.transaction == tx))
        .map(|journal| (lock, journal)))
}

fn read_worker_plan(directory: &Path) -> Result<(Vec<u8>, Plan), Error> {
    let bytes =
        protected::read(&directory.join("plan.json"), feed::MAX_FEED as u64).step("read protected worker plan")?;
    let plan = feed::strict_json(&bytes)?;
    Ok((bytes, plan))
}

fn validate_worker_plan(plan: &Plan, journal: &Journal) -> Result<(), Error> {
    if plan.schema != 1
        || journal.transaction != plan.transaction
        || journal.new_build != plan.candidate.build
        || journal.old_build != plan.previous.build
        || journal.package_sha256 != plan.candidate.package.sha256
    {
        tracing::error!("protected plan identity does not match pending journal");
        return Err(Error::Transaction);
    }
    Ok(())
}

impl Worker {
    fn verify_candidate_manifest(&self, path: &Path) -> Result<(), Error> {
        let machine = policy().step("read protected machine policy")?;
        if self.plan.local {
            let package = msi::local_metadata(
                path,
                self.plan.candidate.package.length,
                self.plan.candidate.package.sha256.clone(),
            )?;
            package.validate(&self.plan.previous.version, self.plan.previous.build, "x64")?;
            if package.release() != self.plan.candidate {
                return Err(Error::Metadata);
            }
            return Ok(());
        }
        catalog_admits(
            &protected::read(&self.directory.join("manifest.json"), feed::MAX_FEED as u64)
                .step("read staged candidate manifest")?,
            &self.roots.feed()?,
            &self.plan,
            &machine,
            windows_build()?,
            now(),
        )
    }
    fn save(&self, journal: &Journal) -> Result<(), Error> {
        protected::write(
            &protected::maintenance()
                .map_err(storage_error("resolve maintenance directory"))?
                .join("pending.json"),
            &json(journal)?,
        )
    }
    fn authorize(
        &self,
        target: &msi::Inventory,
        package: &feed::Package,
        remove: Option<(&msi::Inventory, &feed::Package)>,
    ) -> Result<(), Error> {
        let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
        let auth = MsiAuthorization {
            schema: 1,
            product_code: target.product_code.clone(),
            package_sha256: package.sha256.clone(),
            remove_product_code: remove.map_or_else(String::new, |(i, _)| i.product_code.clone()),
            remove_package_sha256: remove.map_or_else(String::new, |(_, p)| p.sha256.clone()),
        };
        protected::write(&maintenance.join("msi-authorization.json"), &json(&auth)?).step("publish MSI authorization")
    }
    fn verify_interrupted_candidate(&self) -> Result<protected::PinnedFile, Error> {
        let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
        let auth: MsiAuthorization = feed::strict_json(
            &protected::read(&maintenance.join("msi-authorization.json"), 65536)
                .step("read original candidate MSI authorization")?,
        )
        .step("validate original candidate MSI authorization")?;
        let package = &self.plan.candidate.package;
        if !auth.matches_candidate(&self.plan.candidate_inventory.product_code, &package.sha256) {
            return Err(Error::Policy).step("original MSI authorization differs from the verified worker plan");
        }
        let path = cached_msi(&self.plan.candidate)?;
        let pin = protected::pin(&path).map_err(storage_error("pin candidate MSI for interrupted update"))?;
        if protected::hash(&path).step("hash candidate MSI for interrupted update")? != auth.package_sha256 {
            return Err(Error::Signature).step("candidate MSI differs from original durable authorization");
        }
        Ok(pin)
    }
    fn verified_previous_package(&self) -> Result<protected::PinnedFile, Error> {
        let path = cached_msi(&self.plan.previous)?;
        let pin = protected::pin(&path).map_err(storage_error("pin previous package before rollback"))?;
        if protected::hash(&path).step("hash previous package before rollback")? != self.plan.previous.package.sha256 {
            return Err(Error::Signature).step("validate previous package before rollback");
        }
        Ok(pin)
    }
    fn install(&self, rollback: bool) -> Result<InstallOutcome, Error> {
        let (inventory, release, path, removal_inventory, removal_release) = if rollback {
            (
                &self.plan.previous_inventory,
                &self.plan.previous,
                cached_msi(&self.plan.previous)?,
                &self.plan.candidate_inventory,
                &self.plan.candidate,
            )
        } else {
            (
                &self.plan.candidate_inventory,
                &self.plan.candidate,
                cached_msi(&self.plan.candidate)?,
                &self.plan.previous_inventory,
                &self.plan.previous,
            )
        };
        let mut removal_package = removal_release.package.clone();
        let removal = if inventory.product_code != removal_inventory.product_code
            && product_installed(&removal_inventory.product_code)
        {
            removal_package.sha256 = cached_package_hash(&removal_inventory.product_code)?;
            Some((removal_inventory, &removal_package))
        } else {
            None
        };
        // Keep the same pin through authentication, registration and msiexec.
        // The rollback caller already holds verified_previous_package().
        let _package = protected::pin(&path).map_err(storage_error("pin verified MSI"))?;
        if !rollback {
            if protected::hash(&path)? != release.package.sha256 {
                return Err(Error::Signature);
            }
            // Expired metadata must never authorize a new candidate. Restoring
            // the previously verified version remains possible offline.
            self.verify_candidate_manifest(&path)?;
        }
        let repair = product_installed(&inventory.product_code);
        if repair {
            // SecureRepair resolves the registered basename before our MSI
            // actions run. Bind the verified file itself, including for a
            // manual installation originally run under an arbitrary name.
            bind_source(&inventory.product_code, &path)?;
            let mut old_inventory = None;
            // Interrupted CacheRTMFile writes can leave valid-length, zeroed
            // baseline files. Repair can choose that uncompressed source with
            // VerifyMedia=0 even with REINSTALLMODE=vamus. There is no supported
            // per-install bypass. Discard cache entries unless their bytes are
            // proved against the verified MSI so Installer uses its CAB.
            // https://learn.microsoft.com/windows/win32/msi/reinstallmode
            super::patch_cache::scrub(
                &system_dir()?.with_file_name("Installer"),
                inventory,
                || msi::baseline_files(&path, &inventory.product_code),
                |name, hash| {
                    if !rollback {
                        // The candidate inventory was built from the pinned,
                        // hash-checked package's CAB during preparation.
                        return true;
                    }
                    // An old inventory can come from a manual-install snapshot.
                    // Before retaining any matching cache file, prove its
                    // hash against the old package itself. Decode at most once.
                    let proof = old_inventory.get_or_insert_with(|| {
                        let mut random = [0u8; 16];
                        getrandom::fill(&mut random).map_err(storage_error("allocate baseline proof directory"))?;
                        msi::inspect(
                            &path,
                            &self.directory.join(format!("baseline-proof-{}", feed::hex(&random))),
                            self.roots.pins(),
                            release,
                        )
                        .step("verify old MSI payload for baseline cache retention")
                    });
                    proof.as_ref().is_ok_and(|proof| {
                        proof.product_code.eq_ignore_ascii_case(&inventory.product_code)
                            && proof.hashes.get(name).is_some_and(|expected| expected == hash)
                    })
                },
            )
            .step("verify MSI repair baseline cache")?;
        }
        self.authorize(inventory, &release.package, removal)?;
        let mut install = command("msiexec.exe")?;
        install.args(msi_arguments(
            "/i",
            path.as_os_str(),
            &self
                .directory
                .join(if rollback { "rollback.log" } else { "install.log" }),
        ));
        if repair {
            // A same-ProductCode repair must recache this explicitly approved
            // MSI rather than silently repairing from the previous cached one.
            install.args(["REINSTALL=ALL", "REINSTALLMODE=vamus"]);
        }
        let code = run_command(install).step(if rollback {
            "run rollback MSI"
        } else {
            "run candidate MSI"
        })?;
        tracing::info!(code, rollback, "msiexec install exited");
        self.installer_outcome(code, !rollback)
    }
    fn installer_outcome(&self, code: u32, check_candidate: bool) -> Result<InstallOutcome, Error> {
        let result = installed_outcome(code, || {
            check_candidate && self.verify_installation(&self.plan.candidate_inventory).is_ok()
        })?;
        if result == InstallOutcome::RebootRequired {
            // Re-arm this boot's marker for a replacement that still needs
            // reboot, including a rollback MSI after a candidate reboot.
            mark_boot(&self.plan.transaction)?;
        } else if code == 3010 {
            tracing::info!(
                build = self.plan.candidate.build,
                "MSI requested reboot; candidate installation verified, continuing to health check"
            );
        }
        Ok(result)
    }
    fn remove_candidate(&self) -> Result<InstallOutcome, Error> {
        // SAFETY: read-only product state query for the independently inspected ProductCode.
        let state = unsafe {
            windows_sys::Win32::System::ApplicationInstallationAndServicing::MsiQueryProductStateW(
                wide(&self.plan.candidate_inventory.product_code).as_ptr(),
            )
        };
        if state == windows_sys::Win32::System::ApplicationInstallationAndServicing::INSTALLSTATE_UNKNOWN {
            return Ok(InstallOutcome::Installed);
        }
        let cached_hash = cached_package_hash(&self.plan.candidate_inventory.product_code)?;
        let mut cached_package = self.plan.candidate.package.clone();
        cached_package.sha256 = cached_hash;
        self.authorize(&self.plan.candidate_inventory, &cached_package, None)?;
        let mut uninstall = command("msiexec.exe")?;
        uninstall.args(msi_arguments(
            "/x",
            self.plan.candidate_inventory.product_code.as_ref(),
            &self.directory.join("remove-candidate.log"),
        ));
        let code = run_command(uninstall).step("run candidate removal MSI")?;
        tracing::info!(code, "msiexec removal exited");
        self.installer_outcome(code, false)
    }
    fn verify_previous_installation(&self) -> Result<(), Error> {
        let previous = &self.plan.previous_inventory;
        let candidate = &self.plan.candidate_inventory;
        if previous.product_code != candidate.product_code && machine_product_state(&candidate.product_code)?.is_some()
        {
            return Err(Error::Transaction)
                .step("candidate MSI still registered during previous installation verification");
        }
        self.verify_installation(previous)
            .step("verify previous installation before rollback")
    }
    fn verify_installation(&self, inventory: &msi::Inventory) -> Result<(), Error> {
        self.verify_payload(inventory)?;
        if installed_product_code()?.as_str() != inventory.product_code {
            return Err(Error::Transaction).step("Oink registry ProductCode does not match verified inventory");
        }
        if machine_product_state(&inventory.product_code)?.as_deref() != Some("5") {
            return Err(Error::Transaction).step("verified inventory's MSI product is not installed for the machine");
        }
        service_with_config(0, true).step("SCM configuration does not match the installed Oink service")?;
        Ok(())
    }
    fn verify_payload(&self, inventory: &msi::Inventory) -> Result<(), Error> {
        let root = protected::root().map_err(storage_error("resolve installation root for inventory verification"))?;
        for (name, hash) in &inventory.hashes {
            let path = root.join(name);
            let actual = protected::hash(&path).inspect_err(|error| {
                tracing::warn!(%name, %error, build = inventory.build, "cannot read installed inventory file");
            })?;
            if actual != *hash {
                tracing::warn!(%name, build = inventory.build, "installed inventory hash mismatch");
                return Err(Error::Signature);
            }
            if name.ends_with(".exe") {
                signature::verify(&path, self.roots.pins()).step("verify installed executable signature")?;
            }
        }
        let receipt = installed().step("read installed receipt during inventory verification")?;
        if receipt.build != inventory.build {
            tracing::warn!(
                expected = inventory.build,
                actual = receipt.build,
                "installed receipt build mismatch"
            );
            return Err(Error::Transaction);
        }
        Ok(())
    }
    fn health(&self, previous: bool) -> Result<(), Error> {
        let inventory = if previous {
            &self.plan.previous_inventory
        } else {
            &self.plan.candidate_inventory
        };
        self.verify_installation(inventory)?;
        protected::write(&self.directory.join("health-authorized.json"), b"{\"schema\":1}")
            .step("authorize backend health startup")?;
        scm_start()?;
        let live = super::pipe::sessions().map_err(transaction_error("enumerate logged-on sessions"))?;
        // Restart only the same still-logged-on SID/session identities. No token,
        // environment, data directory or privileged user is supplied by IPC.
        for original in &self.plan.sessions {
            if !live.contains(&original.id) {
                continue;
            }
            if STANDARD.encode(security::user_sid(original.id).map_err(|_| Error::Policy)?) != original.sid {
                return Err(Error::Policy);
            }
            if process_current(original).step("validate original session process identity")? {
                continue;
            }
            super::super::backend::spawn_update(
                original.id,
                &STANDARD.decode(&original.sid).map_err(|_| Error::Metadata)?,
            )
            .map_err(transaction_error("spawn backend for original session"))?;
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let mut missing = None;
            for original in &self.plan.sessions {
                if !live.contains(&original.id) {
                    continue;
                }
                let path = self.directory.join(format!("health-{}.json", original.id));
                let proof: HealthProof = match protected::read(&path, 65536).and_then(|b| feed::strict_json(&b)) {
                    Ok(health) => health,
                    Err(error) => {
                        missing = Some((original.id, "proof unavailable", Some(error)));
                        continue;
                    }
                };
                let health = proof.session;
                if now().saturating_sub(proof.observed_unix) > 3 || proof.observed_unix > now() + 1 {
                    missing = Some((original.id, "proof timestamp outside fresh window", None));
                } else if health.id != original.id || health.sid != original.sid || health.build != inventory.build {
                    missing = Some((original.id, "proof session identity or build differs", None));
                } else if !process_current(&health).step("validate health proof process identity")? {
                    missing = Some((original.id, "proof process exited", None));
                }
            }
            let Some((session, condition, error)) = missing else {
                return Ok(());
            };
            if Instant::now() >= deadline {
                tracing::error!(
                    session,
                    condition,
                    ?error,
                    build = inventory.build,
                    "original session health check expired"
                );
                return Err(Error::Transaction);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }
}
fn consistent_machine_product_state(product: &str) -> Result<Option<String>, Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::MsiEnumRelatedProductsW;

    let state = machine_product_state(product)?;
    if state.as_deref() != Some("5") {
        return Ok(state);
    }
    let upgrade = wide(&format!("{{{}}}", msi::UPGRADE));
    let mut index = 0;
    loop {
        let mut related = [0; 39];
        // SAFETY: the upgrade code is terminated and MSI writes one fixed-
        // size brace-delimited GUID. Query machine context separately below.
        let code = unsafe { MsiEnumRelatedProductsW(upgrade.as_ptr(), 0, index, related.as_mut_ptr()) };
        match code {
            ERROR_NO_MORE_ITEMS => return Ok(state),
            ERROR_SUCCESS => {}
            _ => {
                tracing::error!(code, "cannot enumerate related Windows Installer products");
                return Err(Error::Transaction);
            }
        }
        let end = related.iter().position(|value| *value == 0).ok_or(Error::Metadata)?;
        let related = String::from_utf16(&related[..end]).map_err(|_| Error::Metadata)?;
        // Windows may restore a stale older registration after losing
        // power during uninstall. A live current code returning state 5
        // is insufficient if another code is still published for the exact
        // same machine upgrade family. Per-user registrations are ignored.
        if !related.eq_ignore_ascii_case(product) && !matches!(machine_product_state(&related), Ok(None)) {
            tracing::error!(%product, %related, "Windows Installer returned two Oink machine registrations");
            return Err(Error::InstallationRegistration);
        }
        index += 1;
    }
}

fn machine_product_state(product: &str) -> Result<Option<String>, Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::INSTALLPROPERTY_PRODUCTSTATE;
    machine_product_property::<8>(product, INSTALLPROPERTY_PRODUCTSTATE)
}

fn machine_product_property<const N: usize>(
    product: &str,
    property: windows_sys::core::PCWSTR,
) -> Result<Option<String>, Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
    let mut value = [0u16; N];
    let mut length = value.len() as u32;
    // SAFETY: query only the protected inventory ProductCode in machine context.
    let code = unsafe {
        MsiGetProductInfoExW(
            wide(product).as_ptr(),
            ptr::null(),
            MSIINSTALLCONTEXT_MACHINE,
            property,
            value.as_mut_ptr(),
            &mut length,
        )
    };
    match code {
        ERROR_UNKNOWN_PRODUCT => Ok(None),
        ERROR_SUCCESS if (length as usize) < value.len() => String::from_utf16(&value[..length as usize])
            .map(Some)
            .map_err(|_| Error::Metadata),
        _ => {
            tracing::error!(%product, code, "cannot verify machine MSI product registration");
            Err(Error::Transaction)
        }
    }
}

fn can_resume_previous(stage: Stage, verify: impl FnOnce() -> Result<(), Error>) -> bool {
    // The shared transaction driver persists Recovering before requesting a
    // second drain. Verify the old product before that drain: a relaunched old
    // UI is safe to leave running if no MSI replacement is necessary.
    stage == Stage::Recovering && verify().is_ok()
}

fn installed_outcome(code: u32, candidate_verified: impl FnOnce() -> bool) -> Result<InstallOutcome, Error> {
    match outcome(code)? {
        // On Win10 22H2, MSI can rename an in-use mapped DLL, install its
        // replacement at the original path, and return 3010 for the deferred
        // deletion of the renamed file. The usable new payload can pass health
        // immediately. If a live path still needs replacement, its hash or
        // existence check fails and the journal waits for reboot as usual.
        InstallOutcome::RebootRequired if candidate_verified() => Ok(InstallOutcome::Installed),
        result => Ok(result),
    }
}

fn outcome(code: u32) -> Result<InstallOutcome, Error> {
    match code {
        0 => Ok(InstallOutcome::Installed),
        3010 => Ok(InstallOutcome::RebootRequired),
        1618 => Ok(InstallOutcome::Busy),
        _ => {
            tracing::error!(code, "msiexec returned an unexpected exit code");
            Err(Error::Transaction)
        }
    }
}
impl Platform for Worker {
    fn verify_and_lock(&mut self, journal: &Journal) -> Result<(), Error> {
        // run_verified already owns the lock and loaded both records under it.
        if journal.stage == Stage::RepairRequired {
            // The journal is already terminal. Retrying only task disarming
            // needs neither another plan write nor the old SCM policy.
            return Ok(());
        }
        // Refresh the exact executing identity for boot recovery, after exclusive lock.
        // SAFETY: own process pseudo handle and PID are immutable for this lifetime.
        self.plan.worker_pid = unsafe { GetCurrentProcessId() };
        // SAFETY: query-only process pseudo handle.
        let process = unsafe { GetCurrentProcess() };
        self.plan.worker_created_filetime = format!(
            "{:016x}",
            protected::created(process).step("record worker creation time in plan")?
        );
        self.plan.lock_handle = format!("{:016x}", self.lock.0 as usize);
        write_plan(&self.plan)?;
        if self.directory.join("failure-policy.json").exists() {
            let bytes = protected::read(&self.directory.join("failure-policy.json"), 65536)
                .step("read previous service recovery settings")?;
            self.failure = Some(feed::strict_json(&bytes)?);
        }
        self.canceled = journal.stage == Stage::Prepared && self.directory.join("abort.json").exists();
        // The service verified and inspected each package once before persisting
        // this SYSTEM-owned plan. Recovery trusts that protected state.
        Ok(())
    }
    fn persist(&mut self, journal: &Journal) -> Result<(), Error> {
        self.save(journal).step("publish pending.json transition")?;
        self.stage = journal.stage;
        tracing::info!(transaction = %journal.transaction, stage = ?journal.stage, failure = ?journal.failure, "update journal persisted");
        Ok(())
    }
    fn arm_recovery(&mut self) -> Result<(), Error> {
        if self.canceled {
            return Ok(());
        }
        if self.plan.local {
            self.verified_previous_package().map_err(rollback_error)?;
        }
        arm_task(&self.plan, &self.directory).step("register task for worker and boot recovery")?;
        if !self.plan.reboot_marker_armed {
            mark_boot(&self.plan.transaction)?;
            self.plan.reboot_marker_armed = true;
            write_plan(&self.plan)?;
        }
        Ok(())
    }
    fn confirm_drain_and_handover(&mut self) -> Result<(), Error> {
        if self.canceled || self.directory.join("abort.json").exists() {
            return Err(Error::Busy);
        }
        protected::write(&self.directory.join("worker-ready.json"), &json(&self.plan.worker_pid)?)
            .step("publish worker-ready handover")?;
        let deadline = Instant::now() + Duration::from_secs(25);
        while !self.directory.join("drained.json").exists() {
            if self.directory.join("abort.json").exists() || Instant::now() >= deadline {
                return Err(Error::Busy);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let sessions: Vec<Session> = feed::strict_json(
            &protected::read(&self.directory.join("drained.json"), 65536)
                .step("read original session drain acknowledgement")?,
        )?;
        if json(&sessions)? != json(&self.plan.sessions)? {
            return Err(Error::Policy);
        }
        for session in &sessions {
            if STANDARD.encode(security::user_sid(session.id).map_err(|_| Error::Policy)?) != session.sid {
                return Err(Error::Policy);
            }
        }
        Ok(())
    }
    fn stop_owned_processes(&mut self) -> Result<(), Error> {
        if self.startup_gate.is_none() {
            self.startup_gate = Some(
                super::super::startup_gate::block().map_err(storage_error("block UI startup during replacement"))?,
            );
        }
        self.previous_verified = can_resume_previous(self.stage, || self.verify_previous_installation());
        if self.previous_verified {
            tracing::info!(
                build = self.plan.previous.build,
                "previous installation intact; restoring service and sessions"
            );
            return Ok(());
        }
        // Original users already accepted shutdown through their live drain token.
        // Wait for real process exit; never kill by executable name or force a busy backend.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let alive = self
                .plan
                .sessions
                .iter()
                .map(process_current)
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .any(|v| v);
            if !alive {
                break;
            }
            if Instant::now() >= deadline {
                return Err(Error::Busy);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // An interrupted major upgrade can remove the old registration before
        // creating the new one. With the maintenance lock and startup fence
        // held, an absent SCM entry has nothing to suspend or stop.
        let stop_service = self.stage != Stage::Recovering || scm_service_present()?;
        if stop_service && self.failure.is_none() {
            let policy = scm_failure_policy().step("read protected machine policy")?;
            protected::write(&self.directory.join("failure-policy.json"), &json(&policy)?)
                .step("save original service recovery settings")?;
            self.failure = Some(policy);
        }
        if stop_service {
            set_failure_policy(&FailurePolicy::default())?;
            // The saved policy is already durable. Persist its temporary suspension
            // before stopping OinkInput so SCM cannot revive the old policy at boot.
            super::flush_machine_hive("SYSTEM")?;
        } else {
            tracing::info!(transaction = %self.plan.transaction, "OinkInput registration absent during recovery");
        }
        // A failed candidate's newly restarted backend must also ACK the local
        // drain and actually exit before its helper/service may be stopped.
        for process in product_processes(false)? {
            // SAFETY: pinned user product process, wait only; never terminate.
            if unsafe { WaitForSingleObject(process.0, 20000) } != WAIT_OBJECT_0 {
                return Err(Error::Busy);
            }
        }
        let processes = product_processes(true)?;
        if stop_service {
            scm_stop()?;
        }
        for process in processes {
            // SAFETY: pinned product-process handle, bounded wait; no termination privilege.
            if unsafe { WaitForSingleObject(process.0, 15000) } != WAIT_OBJECT_0 {
                return Err(Error::Busy);
            }
        }
        Ok(())
    }
    fn replace_components_and_metadata(&mut self) -> Result<InstallOutcome, Error> {
        self.install(false)
    }
    fn can_finish_interrupted_replacement(&mut self) -> Result<bool, Error> {
        // A fresh MSI installation can lack a full old package. Require a
        // confirmed new boot, and prefer restoring the original installation.
        if !self.plan.reboot_marker_armed || !boot_changed(&self.plan).unwrap_or(false) {
            return Ok(false);
        }
        if self.verify_previous_installation().is_ok()
            || self.plan.rollback_package && self.verified_previous_package().is_ok()
        {
            return Ok(false);
        }
        tracing::info!(transaction = %self.plan.transaction, "will verify the candidate to finish interrupted update");
        Ok(true)
    }
    fn finish_interrupted_replacement(&mut self) -> Result<InstallOutcome, Error> {
        let _candidate = self.verify_interrupted_candidate()?;
        self.stop_owned_processes()?;
        self.install(false)
    }
    fn reboot_observed(&mut self) -> Result<bool, Error> {
        boot_changed(&self.plan)
    }
    fn start_service_under_maintenance(&mut self) -> Result<(), Error> {
        protected::write(&self.directory.join("health-authorized.json"), b"{\"schema\":1}")
            .step("authorize backend health startup")?;
        scm_start()
    }
    fn health_check_original_sessions(&mut self) -> Result<(), Error> {
        self.health(false)
    }
    fn commit_receipt(&mut self) -> Result<(), Error> {
        let destination = cache(self.plan.candidate.build)?;
        protected::directory(&destination).map_err(storage_error("open build cache directory"))?;
        let path = cached_msi(&self.plan.candidate)?;
        let _pin = protected::pin(&path).map_err(storage_error("pin installed source"))?;
        if protected::hash(&path)? != self.plan.candidate.package.sha256 {
            return Err(Error::Signature);
        }
        cache_verified_metadata(
            &destination,
            &self.plan.candidate,
            &self.plan.candidate_inventory,
            protected::write,
        )?;
        let mut machine = policy().step("read protected machine policy")?;
        machine.record_success(self.plan.candidate.build);
        save_policy(&machine).step("persist machine policy after health validation")
    }
    fn restore_previous_components_and_metadata(&mut self) -> Result<InstallOutcome, Error> {
        if self.previous_verified {
            return Ok(InstallOutcome::Installed);
        }
        // Older manual/in-house installations may have no complete prior MSI.
        // Never uninstall a working candidate without an authenticated restore
        // package: that would destroy user data. Preserve it for explicit repair.
        let strategy = restore_package(
            &self.plan.previous_inventory.product_code,
            &self.plan.candidate_inventory.product_code,
            self.plan.rollback_package,
        )
        .step("select authenticated previous package for recovery")?;
        let _package = self.verified_previous_package()?;
        if strategy == RestorePackage::RepairInPlace {
            return self.install(true);
        }
        // Authorize cached /x and verified prior /i separately under one lock.
        match self.remove_candidate()? {
            InstallOutcome::Installed => self.install(true),
            other => Ok(other),
        }
    }
    fn resume_before_replacement(&mut self) -> Result<(), Error> {
        protected::write(&self.directory.join("abort.json"), b"{\"schema\":1}")
            .step("publish abort before replacement")?;
        self.health(true)
    }
    fn health_check_previous(&mut self) -> Result<(), Error> {
        self.health(true)
    }
    fn quarantine_candidate(&mut self) -> Result<(), Error> {
        let mut machine = policy().step("read protected machine policy")?;
        machine.quarantine.insert(self.plan.candidate.build);
        save_policy(&machine).step("persist machine policy after health validation")
    }
    fn restore_failure_policy_and_cleanup(&mut self) -> Result<(), Error> {
        if self.stage == Stage::RolledBack
            && let Some(policy) = &self.failure
        {
            set_failure_policy(policy)?;
            // Keep the task and saved policy available until the restored SCM
            // configuration survives reboot, including a retry after flush failure.
            super::flush_machine_hive("SYSTEM")?;
        }
        super::task::remove(&self.plan.transaction).step("remove worker recovery task")?;
        let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
        let journal =
            protected::read(&maintenance.join("pending.json"), 65536).step("read protected pending journal")?;
        protected::write(&maintenance.join("last-result.json"), &journal)
            .step("publish terminal transaction result")?;
        clear_boot_markers(HKEY_LOCAL_MACHINE, r"Software\Oink")?;
        remove_completed_files(&maintenance, protected::open)?;
        drop(self.startup_gate.take());
        reopen_completed(&self.directory, &self.plan);
        Ok(())
    }
    fn finish_repair_required(&mut self, journal: &Journal) -> Result<(), Error> {
        let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
        protected::write(&maintenance.join("last-result.json"), &json(journal)?)
            .step("publish repair-required transaction result")?;
        // Keep pending and the transaction assets for explicit repair. A
        // scheduled retry has no useful installation work after this terminal.
        super::task::remove(&journal.transaction).step("disarm terminal recovery task")?;
        super::flush_machine_hive("SOFTWARE")
    }
}
fn reopen_completed(directory: &Path, plan: &Plan) {
    // Only after health commit/rollback and pending removal: ordinary UI
    // activation follows the same entry as the installer's Launch Oink.
    if directory.join("drained.json").exists() {
        let reopen = || -> Result<(), Error> {
            let live = super::pipe::sessions().map_err(transaction_error("enumerate logged-on sessions"))?;
            for original in &plan.sessions {
                if live.contains(&original.id)
                    && STANDARD.encode(security::user_sid(original.id).map_err(|_| Error::Policy)?) == original.sid
                {
                    super::super::backend::spawn_update_ui(
                        original.id,
                        &STANDARD.decode(&original.sid).map_err(|_| Error::Metadata)?,
                    )
                    .map_err(transaction_error("reopen UI for original session"))?;
                }
            }
            Ok(())
        };
        if let Err(error) = reopen() {
            // UI activation is best effort after the durable product result;
            // it must not turn an already completed rollback into RepairRequired.
            tracing::warn!(%error, "could not reopen Oink after update");
        }
    }
}
/// The stored catalog bytes still verify and still route the installed build
/// to exactly this candidate, which must not require release-page installation.
fn catalog_admits(
    bytes: &[u8],
    trust: &feed::Trust<'_>,
    plan: &Plan,
    machine: &MachinePolicy,
    windows_build: u32,
    now: i64,
) -> Result<(), Error> {
    let expected = Expected {
        platform: catalog::Platform::Windows,
        architecture: ARCH,
        channel: plan.channel,
    };
    let seen = machine
        .watermarks
        .get(&catalog_watermark(plan.channel))
        .cloned()
        .unwrap_or_default();
    let verified = catalog::verify(bytes, trust, &expected, &seen, now)?;
    feed::verify_version(&plan.candidate.version, &plan.previous.version)?;
    let selected = verified
        .plan(&catalog::Selection {
            installed_build: plan.previous.build,
            successful_build: machine.successful_build,
            quarantine: &machine.quarantine,
            channel: plan.channel,
            os: os_version(windows_build),
            // The user chose this candidate; skipping only hides offers.
            skipped_build: None,
            // A manual check may see a higher marked build. Replay automatic
            // selection for ordinary candidates even when the user approved one.
            check: if catalog::manual_check_only(plan.candidate.minimum_updater_schema) {
                Check::Manual
            } else {
                Check::Automatic
            },
        })
        .map_err(|_| Error::Policy)?;
    if selected.kind == Kind::Manual
        || transaction_release(&selected.release)? != plan.candidate
        || plan.candidate.architecture != ARCH
        || plan.candidate.build <= plan.previous.build.max(machine.successful_build)
        || machine.quarantine.contains(&plan.candidate.build)
    {
        return Err(Error::Policy);
    }
    Ok(())
}
fn cache_verified_metadata(
    directory: &Path,
    release: &feed::Release,
    inventory: &msi::Inventory,
    mut write: impl FnMut(&Path, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    write(&directory.join("release.json"), &json(release)?).step("cache verified release metadata")?;
    write(&directory.join("inventory.json"), &json(inventory)?).step("cache verified installed inventory")
}
fn remove_completed_files(
    maintenance: &Path,
    mut open: impl FnMut(&Path) -> std::io::Result<std::fs::File>,
) -> Result<(), Error> {
    // Keep pending until all other cleanup is durable. A crash before its
    // removal resumes the terminal cleanup, without repeating installation.
    for name in [
        "downloads/candidate.msi",
        "downloads/candidate.new",
        "msi-authorization.json",
        "pending.json",
    ] {
        let path = maintenance.join(name);
        if path.exists() {
            let verified = open(&path).map_err(|error| {
                tracing::error!(record = name, %error, "cannot verify completed maintenance record");
                Error::Storage
            })?;
            drop(verified);
            std::fs::remove_file(path).map_err(|error| {
                tracing::error!(record = name, %error, "cannot remove completed maintenance record");
                Error::Storage
            })?;
        }
    }
    Ok(())
}
fn source_commit(journal: &Journal, build: u64, hash: &str) -> bool {
    super::committed_build(journal, build) && journal.package_sha256 == hash
}

// A pre-fix worker runs from its transaction through commit, even when the
// service has already been replaced. Only the new service can fix that hop.
// Caller holds maintenance.lock, no pending transaction, and cached_inventory
// has matched the installed ProductCode and build to the protected inventory.
fn migrate_legacy_source(receipt: &msi::Receipt, inventory: &msi::Inventory) -> Result<(), Error> {
    let directory = cache(receipt.build)?;
    let legacy = directory.join("package.msi");
    let metadata = directory.join("release.json");
    let result = protected::maintenance()
        .map_err(storage_error("resolve update result"))?
        .join("last-result.json");
    if !metadata.try_exists().map_err(storage_error("check source metadata"))?
        || !result.try_exists().map_err(storage_error("check update result"))?
    {
        return Ok(());
    }
    let rename = legacy.try_exists().map_err(storage_error("check legacy MSI"))?;
    // Also handle interruption between the durable rename and PackageName.
    if !rename && !registered_package_name(&inventory.product_code)?.eq_ignore_ascii_case("candidate.msi") {
        return Ok(());
    }
    let journal = Journal::parse(&protected::read(&result, 65536)?)?;
    let release: feed::Release = feed::strict_json(&protected::read(&metadata, 65536)?)?;
    if !source_commit(&journal, receipt.build, &release.package.sha256) {
        return Ok(());
    }
    if release.version != receipt.version || release.build != receipt.build {
        return Err(Error::Metadata);
    }
    let path = cached_msi(&release)?;
    if rename {
        let _directory = protected::open_one(&directory, true).map_err(storage_error("pin legacy cache directory"))?;
        if protected::hash(&legacy)? != release.package.sha256 {
            return Err(Error::Signature);
        }
        protected::rename_durable(&legacy, &path)?;
    }
    let _pin = protected::pin(&path).map_err(storage_error("pin migrated MSI"))?;
    if protected::hash(&path)? != release.package.sha256 {
        return Err(Error::Signature);
    }
    bind_source(&inventory.product_code, &path)
}

pub(super) fn cleanup_completed() -> Result<(), Error> {
    let _lock = protected::lock().step("acquire exclusive maintenance lock")?;
    if super::read_journal()?.is_some() {
        return Ok(());
    }
    if super::installation_issue().is_some() {
        // There is no installed baseline to capture. The broker and update
        // status report the registration failure, without retrying writes.
        return Ok(());
    }
    let receipt = installed().step("read installed.json receipt")?;
    reconcile_legacy_failure_policy(receipt.build)?;
    let inventory = cached_inventory(&receipt)?;
    migrate_legacy_source(&receipt, &inventory).step("migrate committed MSI source")?;
    if protected::prune_completed(receipt.build).step("prune completed transaction files")? {
        clear_boot_markers(HKEY_LOCAL_MACHINE, r"Software\Oink")?;
    }
    Ok(())
}
fn clear_boot_markers(hive: HKEY, parent: &str) -> Result<(), Error> {
    let mut key = ptr::null_mut();
    // SAFETY: fixed updater-owned registry parent in production; the native
    // regression supplies only a private HKCU fixture. Caller holds the lock.
    let code = unsafe {
        RegOpenKeyExW(
            hive,
            wide(parent).as_ptr(),
            0,
            KEY_READ | KEY_WRITE | DELETE | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if code != 0 {
        tracing::error!(code, "open product registry key to remove boot markers failed");
        return Err(Error::Storage);
    }
    // SAFETY: owned handle with the delete/enumerate/query rights required by
    // RegDeleteTreeW. No pending transaction needs any marker at this point.
    let code = unsafe {
        let code = RegDeleteTreeW(key, wide("UpdateBoot").as_ptr());
        RegCloseKey(key);
        code
    };
    if code != 0 && code != ERROR_FILE_NOT_FOUND {
        tracing::error!(code, "delete volatile boot marker tree failed");
        return Err(Error::Storage);
    }
    Ok(())
}
pub(super) fn process_current(session: &Session) -> Result<bool, Error> {
    // SAFETY: query-only process open; no exit/termination privilege requested.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, session.pid) };
    if raw.is_null() {
        // SAFETY: immediate last-error read for failed OpenProcess.
        return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
            Ok(false)
        } else {
            Err(Error::Policy)
        };
    }
    let process = Handle::new(raw).map_err(|_| Error::Policy)?;
    // SAFETY: owned process handle, nonblocking state query.
    if unsafe { WaitForSingleObject(process.0, 0) } == WAIT_OBJECT_0
        || protected::created(process.0).step("query creation time of worker or session process")? != session.created
    {
        return Ok(false);
    }
    if STANDARD.encode(security::sid_bytes(token(process.0).map_err(|_| Error::Policy)?.0).map_err(|_| Error::Policy)?)
        != session.sid
    {
        return Err(Error::Policy);
    }
    let mut id = 0;
    // SAFETY: process remains pinned and output DWORD valid.
    check(unsafe { ProcessIdToSessionId(session.pid, &mut id) }).map_err(|_| Error::Policy)?;
    if id != session.id {
        return Err(Error::Policy);
    }
    Ok(true)
}
fn product_processes(include_service: bool) -> Result<Vec<Handle>, Error> {
    // SAFETY: read-only system process snapshot.
    let snapshot = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
        .map_err(storage_error("take product process snapshot"))?;
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let root = protected::root().map_err(storage_error("resolve installed Oink directory"))?;
    let mut handles = Vec::new();
    // SAFETY: live snapshot and correctly sized writable entry.
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
    while more != 0 {
        let n = entry
            .szExeFile
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..n]);
        if (include_service || !name.eq_ignore_ascii_case("oink-service.exe"))
            && [
                "oink.exe",
                "oink-agent.exe",
                "oink-service.exe",
                "oink-crash-collector.exe",
            ]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n))
        {
            // SAFETY: pin only candidate product processes; actual image path is checked next.
            let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, entry.th32ProcessID) };
            match Handle::new(raw) {
                Ok(process) => {
                    let image = security::image(process.0).map_err(|_| Error::Policy)?;
                    if image
                        .parent()
                        .is_some_and(|parent| parent.as_os_str().eq_ignore_ascii_case(root.as_os_str()))
                    {
                        handles.push(process);
                    }
                }
                // Toolhelp captures a point-in-time list. If Oink exits before
                // OpenProcess on Win10 22H2, Windows reports a missing PID as
                // ERROR_INVALID_PARAMETER. Other errors still block the update.
                Err(error) if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => {}
                Err(error) => {
                    tracing::warn!(pid = entry.th32ProcessID, %error, "could not open product process from snapshot");
                    return Err(Error::Busy);
                }
            }
        }
        // SAFETY: same live snapshot and output entry.
        more = unsafe { Process32NextW(snapshot.0, &mut entry) };
    }
    Ok(handles)
}
fn inherited_lock(plan: &Plan) -> Result<Option<Handle>, Error> {
    // A boot-recovery process must not trust a stale numeric handle. Only accept
    // the original executing PID+creation identity and its exact protected file.
    // SAFETY: own PID and process pseudo-handle are valid.
    let (pid, process) = unsafe { (GetCurrentProcessId(), GetCurrentProcess()) };
    if plan.worker_pid != pid
        || plan.worker_created_filetime
            != format!(
                "{:016x}",
                protected::created(process).step("query creation time of copied worker")?
            )
    {
        return Ok(None);
    }
    let raw = usize::from_str_radix(&plan.lock_handle, 16).map_err(|_| Error::Metadata)? as HANDLE;
    let mut name = [0u16; 32768];
    // SAFETY: potential inherited handle is queried before being adopted; bounded output.
    let n =
        unsafe { GetFinalPathNameByHandleW(raw, name.as_mut_ptr(), name.len() as u32, FILE_NAME_NORMALIZED) } as usize;
    if n == 0 || n >= name.len() {
        return Err(Error::Policy);
    }
    let actual = String::from_utf16(&name[..n]).map_err(|_| Error::Policy)?;
    let expected = format!(
        r"\\?\{}",
        protected::maintenance()
            .map_err(storage_error("resolve maintenance directory"))?
            .join("maintenance.lock")
            .display()
    );
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err(Error::Policy);
    }
    Handle::new(raw).map(Some).map_err(|_| Error::Policy)
}
fn worker_lock(directory: &Path) -> Result<Handle, Error> {
    match protected::lock() {
        Err(Error::Busy) => {
            // The service may have duplicated the already held lock into this
            // process. Use the pre-lock plan only to identify that handle.
            let (_, bootstrap) = read_worker_plan(directory)?;
            inherited_lock(&bootstrap)?.ok_or(Error::Busy)
        }
        result => result,
    }
}
fn mark_boot(transaction: &str) -> Result<(), Error> {
    let mut key = ptr::null_mut();
    let descriptor =
        security::system_security().map_err(storage_error("construct SYSTEM security descriptor for boot marker"))?;
    let attrs = descriptor.attrs();
    // SAFETY: fixed validated transaction child of HKLM; volatile keys disappear
    // at reboot without relying on wall-clock changes to identify a new boot.
    let code = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(&format!(r"Software\Oink\UpdateBoot\{transaction}")).as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_VOLATILE,
            KEY_READ | KEY_WRITE | KEY_WOW64_64KEY,
            &attrs,
            &mut key,
            ptr::null_mut(),
        )
    };
    if code != 0 {
        tracing::error!(code, "create volatile transaction boot marker failed");
        return Err(Error::Storage);
    }
    // SAFETY: RegCreateKeyEx returned an owned registry handle.
    unsafe {
        RegCloseKey(key);
    }
    Ok(())
}
fn boot_changed(plan: &Plan) -> Result<bool, Error> {
    if !plan.reboot_marker_armed {
        tracing::error!("no boot marker was armed for pending reboot");
        return Err(Error::Transaction);
    }
    let mut key = ptr::null_mut();
    // SAFETY: read-only fixed volatile marker query.
    let code = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(&format!(r"Software\Oink\UpdateBoot\{}", plan.transaction)).as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(true);
    }
    if code != 0 {
        tracing::error!(code, "query volatile transaction boot marker failed");
        return Err(Error::Storage);
    }
    // SAFETY: valid query-only registry handle.
    unsafe {
        RegCloseKey(key);
    }
    Ok(false)
}
pub(super) fn recovery_task_xml(transaction: &str, directory: &Path) -> Result<String, Error> {
    let escape = |s: String| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
    };
    // The COM API receives UTF-16 BSTR, while the diagnostic file is UTF-8:
    // leave encoding unspecified. ServiceAccount is a registration flag, not
    // a valid XML LogonType; task::register supplies TASK_LOGON_SERVICE_ACCOUNT.
    Ok(format!(
        r#"<?xml version="1.0"?><Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task"><RegistrationInfo><SecurityDescriptor>O:SYG:SYD:P(A;;GA;;;SY)</SecurityDescriptor></RegistrationInfo><Triggers><BootTrigger><Enabled>true</Enabled><Delay>PT30S</Delay></BootTrigger><TimeTrigger><Repetition><Interval>PT1M</Interval></Repetition><StartBoundary>{}</StartBoundary><Enabled>true</Enabled></TimeTrigger></Triggers><Principals><Principal id="System"><UserId>S-1-5-18</UserId><RunLevel>HighestAvailable</RunLevel></Principal></Principals><Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy><DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries><StopIfGoingOnBatteries>false</StopIfGoingOnBatteries><StartWhenAvailable>true</StartWhenAvailable><ExecutionTimeLimit>PT30M</ExecutionTimeLimit></Settings><Actions Context="System"><Exec><Command>{}</Command><Arguments>{}</Arguments><WorkingDirectory>{}</WorkingDirectory></Exec></Actions></Task>"#,
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|_| Error::Clock)?,
        escape(directory.join("worker.exe").display().to_string()),
        transaction,
        escape(directory.display().to_string())
    ))
}
fn arm_task(plan: &Plan, directory: &Path) -> Result<(), Error> {
    let task = recovery_task_xml(&plan.transaction, directory)?;
    let path = directory.join("task.xml");
    protected::write(&path, task.as_bytes()).step("write worker recovery task definition")?;
    super::task::register(&plan.transaction, &task)
}
struct ScHandle(SC_HANDLE);
impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: owned SCM handle has the dedicated SCM close function.
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}
fn service(access: u32) -> Result<ScHandle, Error> {
    service_with_config(access, false)
}
fn service_manager() -> Result<ScHandle, Error> {
    // SAFETY: local SCM, minimum connect rights.
    let raw = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if raw.is_null() {
        tracing::error!(error = %std::io::Error::last_os_error(), "connect to local service control manager failed");
        return Err(Error::Storage);
    }
    Ok(ScHandle(raw))
}
fn scm_service_present() -> Result<bool, Error> {
    let manager = service_manager()?;
    // SAFETY: query-only open of the fixed updater service name.
    let service = unsafe { OpenServiceW(manager.0, wide("OinkInput").as_ptr(), SERVICE_QUERY_STATUS) };
    if service.is_null() {
        let error = std::io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) {
            Ok(false)
        } else {
            Err(storage_error("check OinkInput registration for recovery")(error))
        };
    }
    let _service = ScHandle(service);
    Ok(true)
}
// A running service can outlive its configuration. Refuse the handoff
// before publishing pending state: only the standalone MSI can repair SCM.
fn config_error(error: std::io::Error) -> Error {
    tracing::error!(%error, "cannot read installed OinkInput configuration");
    match error.raw_os_error().map(|code| code as u32) {
        Some(
            ERROR_FILE_NOT_FOUND
            | ERROR_PATH_NOT_FOUND
            | ERROR_INVALID_DATA
            | ERROR_SERVICE_MARKED_FOR_DELETE
            | ERROR_SERVICE_DOES_NOT_EXIST,
        ) => Error::RepairRequired,
        _ => Error::Policy,
    }
}

fn service_with_config(access: u32, require_auto_start: bool) -> Result<ScHandle, Error> {
    let manager = service_manager()?;
    // SAFETY: fixed installed service name, access chosen by trusted worker code only.
    let raw = unsafe { OpenServiceW(manager.0, wide("OinkInput").as_ptr(), access | SERVICE_QUERY_CONFIG) };
    if raw.is_null() {
        let error = std::io::Error::last_os_error();
        if matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_SERVICE_MARKED_FOR_DELETE | ERROR_SERVICE_DOES_NOT_EXIST)
        ) {
            return Err(config_error(error));
        }
        return Err(storage_error("open installed OinkInput service failed")(error));
    }
    let service = ScHandle(raw);
    let mut storage = [0usize; 8192 / size_of::<usize>()];
    let mut needed = 0;
    let config = storage.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
    // SAFETY: aligned bounded output; all config pointers stay inside its lifetime.
    unsafe {
        check(QueryServiceConfigW(
            service.0,
            config,
            size_of_val(&storage) as u32,
            &mut needed,
        ))
        .map_err(config_error)?;
        let equals = |raw: *const u16, expected: &[u16]| -> bool {
            !raw.is_null()
                && expected
                    .iter()
                    .enumerate()
                    .all(|(index, value)| *raw.add(index) == *value)
        };
        let expected = wide(&format!(
            "\"{}\"",
            protected::root()
                .map_err(storage_error("resolve installed Oink directory"))?
                .join("oink-service.exe")
                .display()
        ));
        if (*config).dwServiceType != SERVICE_WIN32_OWN_PROCESS
            || (require_auto_start && (*config).dwStartType != SERVICE_AUTO_START)
            || !equals((*config).lpServiceStartName, &wide("LocalSystem"))
            || !equals((*config).lpBinaryPathName, &expected)
        {
            return Err(Error::Policy);
        }
    }
    Ok(service)
}
fn wait_service(service: &ScHandle, expected: u32) -> Result<(), Error> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut length = 0;
        // SAFETY: owned query-status handle and correctly sized output struct.
        check(unsafe {
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                ptr::addr_of_mut!(status).cast(),
                size_of_val(&status) as u32,
                &mut length,
            )
        })
        .map_err(transaction_error("query OinkInput service status"))?;
        if status.dwCurrentState == expected {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Busy);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
fn scm_stop() -> Result<(), Error> {
    let service = service(SERVICE_STOP | SERVICE_QUERY_STATUS)?;
    let mut status = SERVICE_STATUS::default();
    // SAFETY: fixed service normal STOP, SCM owns helper cleanup; no process kill.
    if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } == 0 {
        // SAFETY: immediate last error from ControlService.
        let code = unsafe { GetLastError() };
        if code != ERROR_SERVICE_NOT_ACTIVE {
            tracing::error!(code, "stop OinkInput service failed");
            return Err(Error::Transaction);
        }
    }
    wait_service(&service, SERVICE_STOPPED)
}
fn scm_start() -> Result<(), Error> {
    let service = service(SERVICE_START | SERVICE_QUERY_STATUS)?;
    // SAFETY: fixed service starts with no arbitrary arguments.
    if unsafe { StartServiceW(service.0, 0, ptr::null()) } == 0 {
        // SAFETY: immediate last error from StartServiceW.
        let code = unsafe { GetLastError() };
        if code != ERROR_SERVICE_ALREADY_RUNNING {
            tracing::error!(code, "start the verified OinkInput service failed");
            return Err(Error::Transaction);
        }
    }
    wait_service(&service, SERVICE_RUNNING)
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailurePolicy {
    reset: u32,
    reboot: String,
    command: String,
    actions: Vec<(i32, u32)>,
}
fn scm_failure_policy() -> Result<FailurePolicy, Error> {
    let service = service(SERVICE_QUERY_CONFIG)?;
    let mut buffer = vec![0usize; 8192 / size_of::<usize>()];
    let mut needed = 0;
    // SAFETY: aligned output storage, documented max service config size.
    check(unsafe {
        QueryServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            buffer.as_mut_ptr().cast(),
            size_of_val(buffer.as_slice()) as u32,
            &mut needed,
        )
    })
    .map_err(storage_error("read OinkInput recovery settings"))?;
    // SAFETY: successful config query owns all interior pointers until buffer drops.
    unsafe {
        let policy = &*buffer.as_ptr().cast::<SERVICE_FAILURE_ACTIONSW>();
        if policy.cActions > 32 {
            return Err(Error::Metadata);
        }
        let string = |raw: *const u16| -> Result<String, Error> {
            if raw.is_null() {
                return Ok(String::new());
            }
            let mut length = 0;
            while length < 4096 && *raw.add(length) != 0 {
                length += 1;
            }
            if length == 4096 {
                return Err(Error::Metadata);
            }
            String::from_utf16(std::slice::from_raw_parts(raw, length)).map_err(|_| Error::Metadata)
        };
        Ok(FailurePolicy {
            reset: policy.dwResetPeriod,
            reboot: string(policy.lpRebootMsg)?,
            command: string(policy.lpCommand)?,
            actions: if policy.cActions == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(policy.lpsaActions, policy.cActions as usize)
                    .iter()
                    .map(|a| (a.Type, a.Delay))
                    .collect()
            },
        })
    }
}
fn set_failure_policy(policy: &FailurePolicy) -> Result<(), Error> {
    if policy.actions.len() > 32 {
        return Err(Error::Metadata);
    }
    // SCM requires SERVICE_START for a configuration containing RESTART.
    let restart = policy.actions.iter().any(|(kind, _)| *kind == SC_ACTION_RESTART);
    let service = service(SERVICE_CHANGE_CONFIG | if restart { SERVICE_START } else { 0 })?;
    let mut actions: Vec<_> = policy
        .actions
        .iter()
        .map(|(kind, delay)| SC_ACTION {
            Type: *kind,
            Delay: *delay,
        })
        .collect();
    let (mut reboot, mut command) = (wide(&policy.reboot), wide(&policy.command));
    let mut native = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: policy.reset,
        lpRebootMsg: reboot.as_mut_ptr(),
        lpCommand: command.as_mut_ptr(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    // SAFETY: fixed service and owned backing arrays/strings; restores only saved original policy.
    check(unsafe {
        ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            ptr::addr_of_mut!(native).cast(),
        )
    })
    .map_err(storage_error("set OinkInput recovery settings"))
}

fn legacy_commit_for_038(journal: &Journal, build: u64) -> bool {
    // Public 0.3.2 through 0.3.5 used the original monotonic build counter.
    (matches!(journal.old_build, 93 | 100 | 108 | 113) || (306000..308000).contains(&journal.old_build))
        && (308000..309000).contains(&build)
        && super::committed_build(journal, build)
}

fn reconcile_legacy_failure_policy(build: u64) -> Result<(), Error> {
    // Caller holds maintenance.lock. The old worker writes the saved actions
    // before removing pending.json and releases the lock only when finished.
    if !(308000..309000).contains(&build) {
        return Ok(());
    }
    let dir = protected::maintenance().map_err(storage_error("resolve legacy update result directory"))?;
    for name in ["pending.json", "msi-authorization.json"] {
        if dir
            .join(name)
            .try_exists()
            .map_err(storage_error("check legacy maintenance completion"))?
        {
            return Ok(());
        }
    }
    let result = dir.join("last-result.json");
    if !result
        .try_exists()
        .map_err(storage_error("check for terminal legacy update result"))?
    {
        return Ok(());
    }
    let bytes = protected::read(&result, 65536).step("read terminal legacy update result")?;
    let journal = Journal::parse(&bytes).step("validate terminal legacy update result")?;
    if !legacy_commit_for_038(&journal, build) {
        return Ok(());
    }
    // Existing completed-transaction pruning consumes this snapshot. Reconcile
    // once so future starts respect administrator changes to the SCM policy.
    let transaction = transaction_dir(&journal.transaction).step("resolve legacy update transaction")?;
    let saved = transaction.join("failure-policy.json");
    if !saved
        .try_exists()
        .map_err(storage_error("check legacy service recovery snapshot"))?
    {
        return Ok(());
    }
    let _: FailurePolicy = feed::strict_json(
        &protected::read(&saved, 65536).step("validate protected legacy service recovery snapshot")?,
    )?;

    // packaging/windows InstallerCA::ConfigureServiceRecovery applies this
    // policy for 0.3.8. Published workers from 0.3.2 through 0.3.7 overwrite the actions.
    const ACTIONS: [(i32, u32); 3] = [
        (SC_ACTION_RESTART, 5000),
        (SC_ACTION_RESTART, 5000),
        (SC_ACTION_NONE, 0),
    ];
    const RESET_SECONDS: u32 = 86400;
    let mut policy = scm_failure_policy()?;
    let actions_changed = policy.actions != ACTIONS || policy.reset != RESET_SECONDS;
    if actions_changed {
        policy.actions = ACTIONS.to_vec();
        policy.reset = RESET_SECONDS;
        set_failure_policy(&policy)?;
    }

    let query = service(SERVICE_QUERY_CONFIG)?;
    let mut flag = SERVICE_FAILURE_ACTIONS_FLAG::default();
    let mut needed = 0;
    // SAFETY: query-only handle and fixed writable buffer.
    check(unsafe {
        QueryServiceConfig2W(
            query.0,
            SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
            ptr::addr_of_mut!(flag).cast(),
            size_of_val(&flag) as u32,
            &mut needed,
        )
    })
    .map_err(storage_error("query OinkInput non-crash failure flag"))?;
    let flag_changed = flag.fFailureActionsOnNonCrashFailures != 0;
    if flag_changed {
        // A changed non-crash flag becomes active at the next system start.
        // Record the MSI setting without rebooting the machine.
        let service = service(SERVICE_CHANGE_CONFIG)?;
        flag.fFailureActionsOnNonCrashFailures = 0;
        // SAFETY: verified service and initialized policy flag.
        check(unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_FAILURE_ACTIONS_FLAG,
                ptr::addr_of!(flag).cast(),
            )
        })
        .map_err(storage_error("restore OinkInput crash-only recovery flag"))?;
    }
    // The caller may now prune the legacy snapshot. Also flush when readback
    // already matches, since a previous attempt could have failed at this boundary.
    super::flush_machine_hive("SYSTEM")?;
    if actions_changed || flag_changed {
        tracing::info!(%journal.transaction, build, actions_changed, flag_changed, "reestablished MSI service recovery after legacy worker commit");
    }
    Ok(())
}

fn cached_package_hash(product: &str) -> Result<String, Error> {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
    let mut buffer = [0u16; 32768];
    let mut length = buffer.len() as u32;
    // SAFETY: exact verified ProductCode, read-only Windows Installer cache lookup.
    let code = unsafe {
        MsiGetProductInfoW(
            wide(product).as_ptr(),
            wide("LocalPackage").as_ptr(),
            buffer.as_mut_ptr(),
            &mut length,
        )
    };
    if code != 0 || length as usize >= buffer.len() {
        return Err(Error::Metadata);
    }
    let path = PathBuf::from(String::from_utf16(&buffer[..length as usize]).map_err(|_| Error::Metadata)?);
    let installer = system_dir()?
        .parent()
        .ok_or(Error::Storage)
        .step("system directory has no parent for MSI cache lookup")?
        .join("Installer");
    let mut file = protected::cached_msi(&path, &installer).map_err(|_| Error::Policy)?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).map_err(storage_error("hash cached Windows Installer package"))?;
    Ok(feed::hex(&hasher.finalize()))
}

fn product_installed(product: &str) -> bool {
    use windows_sys::Win32::System::ApplicationInstallationAndServicing::*;
    // SAFETY: only a ProductCode validated from the read-only signed MSI database.
    unsafe { MsiQueryProductStateW(wide(product).as_ptr()) != INSTALLSTATE_UNKNOWN }
}

/// Preserve the producer's schema, including absent optional fields. Only the
/// three runtime values already understood by every released worker may change.
fn relaunch_plan(original: &[u8], plan: &Plan) -> Result<Vec<u8>, Error> {
    let mut value: serde_json::Value = feed::strict_json(original)?;
    value["lock_handle"] = plan.lock_handle.clone().into();
    value["worker_pid"] = plan.worker_pid.into();
    value["worker_created_filetime"] = plan.worker_created_filetime.clone().into();
    serde_json::to_vec(&value).map_err(|_| Error::Metadata)
}

/// A committed journal is authority for cleanup only when the installed build
/// agrees. The exclusive lock keeps a still-running old worker in charge.
pub(super) fn finish_committed() -> Result<bool, Error> {
    let maintenance = protected::maintenance().map_err(storage_error("resolve maintenance directory"))?;
    let _lock = protected::lock().step("acquire exclusive maintenance lock")?;
    let bytes = protected::read(&maintenance.join("pending.json"), 65536).step("read protected pending journal")?;
    let journal = Journal::parse(&bytes)?;
    let build = installed().step("read installed.json receipt")?.build;
    if !super::committed_build(&journal, build) {
        return Ok(false);
    }
    let directory = transaction_dir(&journal.transaction).step("resolve transaction directory from pending journal")?;
    let plan = protected::read(&directory.join("plan.json"), feed::MAX_FEED as u64)
        .and_then(|bytes| feed::strict_json::<Plan>(&bytes))
        .ok();
    super::task::remove(&journal.transaction).step("remove committed recovery task")?;
    protected::write(&maintenance.join("last-result.json"), &bytes).step("publish terminal transaction result")?;
    clear_boot_markers(HKEY_LOCAL_MACHINE, r"Software\Oink")?;
    remove_completed_files(&maintenance, protected::open)?;
    super::invalidate_observation();
    if let Some(plan) = plan {
        reopen_completed(&directory, &plan);
    }
    // Removal of the transaction tree uses the existing no-reparse walker in
    // prune_completed, after pending is gone; do not recurse via std::fs.
    reconcile_legacy_failure_policy(build)?;
    protected::prune_completed(build).step("prune committed transaction files")?;
    tracing::info!(transaction = %journal.transaction, "service completed committed update cleanup");
    Ok(true)
}

/// Recovery entry while SCM is still alive handles a crash before task arming.
/// Once the task exists it independently covers service death and reboot.
pub(super) fn resume_pending() -> Result<Option<Handle>, Error> {
    let (lock, journal) = match locked_pending(
        || protected::lock().step("acquire exclusive maintenance lock"),
        super::read_journal,
        None,
    ) {
        Ok(Some(locked)) => locked,
        Ok(None) => return Ok(None),
        Err(Error::Busy) => return observe_worker(),
        Err(error) => return Err(error),
    };
    if journal.stage == Stage::RepairRequired {
        return Err(Error::RepairRequired);
    }
    let directory = transaction_dir(&journal.transaction).step("resolve transaction directory from pending journal")?;
    let (original, mut plan) = read_worker_plan(&directory)?;
    validate_worker_plan(&plan, &journal)?;
    let roots = PackageTrust::compiled(plan.local)?;
    let worker = directory.join("worker.exe");
    signature::verify(&worker, roots.pins())?;
    if protected::hash(&worker).step("verify copied worker before relaunch")? != plan.worker_sha256 {
        return Err(Error::Signature);
    }
    let tx = plan.transaction.clone();
    launch_worker(&worker, &tx, &lock, |pid, created, remote_lock| {
        plan.lock_handle = format!("{remote_lock:016x}");
        plan.worker_pid = pid;
        plan.worker_created_filetime = created;
        // Preserve the schema understood by the signed worker being relaunched.
        protected::write(&directory.join("plan.json"), &relaunch_plan(&original, &plan)?)
            .step("update relaunched worker identity in existing plan")
    })
    .map(Some)
}

fn observe_worker() -> Result<Option<Handle>, Error> {
    // With no lock, only watch a live, already recorded process. In particular
    // a stale observation cannot be used to publish a plan or start a worker.
    let Some(journal) = super::read_journal()? else {
        return Ok(None);
    };
    if journal.stage == Stage::RepairRequired {
        return Err(Error::RepairRequired);
    }
    let directory = transaction_dir(&journal.transaction).step("resolve transaction directory from pending journal")?;
    let (_, plan) = read_worker_plan(&directory)?;
    validate_worker_plan(&plan, &journal)?;
    if plan.worker_pid != 0 {
        // SAFETY: query-only pinned process, no terminate/start capability.
        let opened = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, plan.worker_pid) };
        if let Ok(process) = Handle::new(opened) {
            // SAFETY: owned process, nonblocking liveness query.
            if unsafe { WaitForSingleObject(process.0, 0) } == WAIT_TIMEOUT
                && plan.worker_created_filetime
                    == format!(
                        "{:016x}",
                        protected::created(process.0).step("query creation time of worker or session process")?
                    )
            {
                return Ok(Some(process));
            }
        }
    }
    Err(Error::Busy)
}

#[cfg(test)]
#[path = "tests/worker_environment.rs"]
mod environment_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_upgrade_rejects_missing_or_changed_media_before_inspection() {
        for (size, digest) in [(None, "a"), (Some(3), "b"), (Some(2), "a"), (Some(0), "a")] {
            assert_eq!(match_media(size, digest, 3, "a"), Err(Error::RollbackUnavailable));
        }
        assert_eq!(match_media(Some(3), "a", 3, "a"), Ok(()));
    }

    #[test]
    fn local_upgrade_requires_exact_previous_inventory() {
        let old = msi::Inventory {
            build: 307005,
            product_code: "old".into(),
            hashes: [("oink.exe".into(), "hash".into())].into(),
        };
        assert_eq!(match_rollback(&old, &old), Ok(()));
        let mut wrong = old.clone();
        wrong.product_code = "other".into();
        assert_eq!(match_rollback(&old, &wrong), Err(Error::RollbackUnavailable));
        wrong = old.clone();
        wrong.hashes.clear();
        assert_eq!(match_rollback(&old, &wrong), Err(Error::RollbackUnavailable));
        wrong = old.clone();
        wrong.build += 1;
        assert_eq!(match_rollback(&old, &wrong), Err(Error::RollbackUnavailable));
    }

    #[test]
    fn rollback_baseline_requires_receipt_build_to_match_registered_version() {
        assert_eq!(check_baseline_version(308930, Some("0.4.46786")), Ok(()));
        assert_eq!(
            check_baseline_version(308930, Some("0.4.44861")),
            Err(Error::InstallationRegistration)
        );
        assert_eq!(
            check_baseline_version(308930, None),
            Err(Error::InstallationRegistration)
        );
    }

    #[test]
    fn rollback_baseline_replaces_only_a_stale_capture() {
        let prior = "{8DCCA1F5-A7D1-5DE0-958A-6B0AA237AFA4}";
        let current = "{1559B03D-7837-57CA-A706-5FA0B1C81F4F}";
        let inventory = msi::Inventory {
            product_code: prior.to_owned(),
            build: 308930,
            hashes: Default::default(),
        };
        assert_eq!(
            reusable_baseline(&inventory, 308930, prior, || unreachable!()),
            Ok(true)
        );
        assert_eq!(reusable_baseline(&inventory, 308930, current, || Ok(false)), Ok(false));
        assert_eq!(
            reusable_baseline(&inventory, 308930, current, || Ok(true)),
            Err(Error::Metadata)
        );
        assert_eq!(
            reusable_baseline(&inventory, 308931, current, || unreachable!()),
            Err(Error::Metadata)
        );
    }

    #[test]
    fn missing_machine_registration_is_not_update_storage_failure() {
        let code = || "{A2902E75-F948-438A-982B-8DA770FC303D}".to_owned();
        let missing = Err(Error::InstallationRegistration);
        for error in [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_UNSUPPORTED_TYPE] {
            assert_eq!(
                require_machine_registration(Err(error), None, |_| unreachable!()),
                missing
            );
        }
        assert_eq!(
            require_machine_registration(Ok(String::new()), None, |_| unreachable!()),
            missing
        );
        assert_eq!(require_machine_registration(Ok(code()), None, |_| Ok(None)), missing);
        assert_eq!(
            require_machine_registration(Ok(code()), None, |_| Ok(Some("1".into()))),
            missing
        );
        assert_eq!(
            require_machine_registration(Ok(code()), None, |_| Ok(Some("5".into()))),
            Ok(())
        );
        assert_eq!(
            require_machine_registration(Ok(code()), None, |_| Err(Error::Transaction)),
            Err(Error::Transaction)
        );
        assert_eq!(
            require_machine_registration(Err(ERROR_ACCESS_DENIED), None, |_| unreachable!()),
            Err(Error::Storage)
        );
        assert_eq!(
            require_machine_registration(Ok(code()), None, |_| Err(Error::InstallationRegistration)),
            missing
        );
    }

    #[test]
    fn missing_service_configuration_calls_for_a_standalone_repair() {
        for code in [
            ERROR_FILE_NOT_FOUND,
            ERROR_PATH_NOT_FOUND,
            ERROR_INVALID_DATA,
            ERROR_SERVICE_MARKED_FOR_DELETE,
        ] {
            assert_eq!(
                config_error(std::io::Error::from_raw_os_error(code as i32)),
                Error::RepairRequired
            );
        }
        assert_eq!(
            config_error(std::io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)),
            Error::Policy
        );
    }

    #[test]
    fn matching_uninstall_intent_blocks_an_otherwise_registered_msi() {
        let product = "{A2902E75-F948-438A-982B-8DA770FC303D}";
        let marker = product.to_ascii_lowercase();
        assert_eq!(
            require_machine_registration(Ok(product.into()), Some(&marker), |_| unreachable!()),
            Err(Error::UninstallInterrupted)
        );
        assert_eq!(
            require_machine_registration(
                Ok(product.into()),
                Some("{8DCCA1F5-A7D1-5DE0-958A-6B0AA237AFA4}"),
                |_| Ok(Some("5".into()))
            ),
            Ok(())
        );
    }

    fn handoff_pending(
        before: &Journal,
        after: Option<&Journal>,
        scheduled_transaction: Option<&str>,
    ) -> Option<Journal> {
        use std::os::windows::{fs::OpenOptionsExt, io::IntoRawHandle};

        let temporary = tempfile::tempdir().unwrap();
        let lock_path = temporary.path().join("maintenance.lock");
        let pending_path = temporary.path().join("pending.json");
        let open = || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&lock_path)
                .map_err(|error| match error.raw_os_error() {
                    Some(code) if code == ERROR_SHARING_VIOLATION as i32 => Error::Busy,
                    _ => Error::Storage,
                })?;
            Handle::new(file.into_raw_handle()).map_err(|_| Error::Storage)
        };
        let predecessor = open().unwrap();
        std::fs::write(&pending_path, json(before).unwrap()).unwrap();
        let read = || match std::fs::read(&pending_path) {
            Ok(bytes) => Journal::parse(&bytes).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Error::Storage),
        };

        locked_pending(
            || {
                assert!(matches!(open(), Err(Error::Busy)));
                // Complete the previous owner's write before its exact handle
                // closes. The next open is the contender's acquisition.
                if let Some(after) = after {
                    std::fs::write(&pending_path, json(after).unwrap()).unwrap();
                } else {
                    std::fs::remove_file(&pending_path).unwrap();
                }
                drop(predecessor);
                open()
            },
            read,
            scheduled_transaction,
        )
        .unwrap()
        .map(|(_, journal)| journal)
    }

    #[test]
    fn scheduled_recovery_uses_only_its_live_transaction_after_lock_handoff() {
        let original = Journal::new("a".repeat(32), 308965, 308966, "b".repeat(64)).unwrap();
        let mut replacing = original.clone();
        replacing.stage = Stage::Replacing;
        let mut rolled_back = replacing.clone();
        rolled_back.stage = Stage::RolledBack;
        let mut next = original.clone();
        next.transaction = "c".repeat(32);

        let tx = Some(replacing.transaction.as_str());
        assert_eq!(handoff_pending(&replacing, None, tx), None);
        assert_eq!(handoff_pending(&replacing, Some(&next), tx), None);
        assert_eq!(handoff_pending(&replacing, Some(&rolled_back), tx), Some(rolled_back));
    }

    #[test]
    fn service_recovery_selects_the_current_journal_after_lock_handoff() {
        let mut replacing = Journal::new("a".repeat(32), 308965, 308966, "b".repeat(64)).unwrap();
        replacing.stage = Stage::Replacing;
        let mut waiting = replacing.clone();
        waiting.stage = Stage::RollbackAwaitingReboot;
        waiting.rollback_attempted = true;
        let next = Journal::new("c".repeat(32), 308965, 308967, "d".repeat(64)).unwrap();

        assert_eq!(handoff_pending(&replacing, Some(&waiting), None), Some(waiting));
        assert_eq!(handoff_pending(&replacing, None, None), None);
        assert_eq!(handoff_pending(&replacing, Some(&next), None), Some(next));
        assert!(matches!(
            locked_pending(|| Err(Error::Busy), || panic!("read before acquiring lock"), None),
            Err(Error::Busy)
        ));
    }

    #[test]
    fn interrupted_candidate_requires_the_original_authorized_product_and_hash() {
        let product = "{01234567-89AB-CDEF-0123-456789ABCDEF}";
        let package = b"the verified candidate MSI";
        let digest = feed::hex(&Sha256::digest(package));
        let original = format!(
            r#"{{"schema":1,"product_code":"{product}","package_sha256":"{digest}","remove_product_code":"","remove_package_sha256":""}}"#
        );
        let auth: MsiAuthorization = feed::strict_json(original.as_bytes()).unwrap();
        assert_eq!(json(&auth).unwrap(), original.as_bytes());
        assert!(auth.matches_candidate(product, &digest));
        assert!(!auth.matches_candidate("{01234567-89AB-CDEF-0123-456789ABCDE0}", &digest));
        assert!(!auth.matches_candidate(product, &feed::hex(&Sha256::digest(&package[..10]))));
        assert!(feed::strict_json::<MsiAuthorization>(&original.as_bytes()[..50]).is_err());
    }
    #[test]
    fn service_policy_reconciliation_requires_a_legacy_commit_into_this_installation() {
        let mut journal = Journal::new("a".repeat(32), 307005, 308981, "b".repeat(64)).unwrap();
        assert!(!legacy_commit_for_038(&journal, 308981));
        journal.stage = Stage::Committed;
        assert!(legacy_commit_for_038(&journal, 308981));
        assert!(!legacy_commit_for_038(&journal, 308982));
        for old in [93, 100, 108, 113] {
            journal.old_build = old;
            assert!(legacy_commit_for_038(&journal, 308981));
            journal.stage = Stage::RolledBack;
            assert!(!legacy_commit_for_038(&journal, 308981));
            journal.stage = Stage::Committed;
        }
        for other in [92, 94, 107, 114, 302093, 305113] {
            journal.old_build = other;
            assert!(!legacy_commit_for_038(&journal, 308981));
        }
        journal.old_build = 308001;
        assert!(!legacy_commit_for_038(&journal, 308981));
        journal.old_build = 305001;
        assert!(!legacy_commit_for_038(&journal, 308981));
        journal.old_build = 306001;
        journal.new_build = 309001;
        assert!(!legacy_commit_for_038(&journal, 309001));
    }

    #[test]
    fn only_recovery_can_keep_the_verified_previous_installation_running() {
        assert!(!can_resume_previous(Stage::Stopping, || panic!(
            "normal update must drain"
        )));
        assert!(can_resume_previous(Stage::Recovering, || Ok(())));
        for error in [Error::Signature, Error::Storage, Error::Transaction, Error::Policy] {
            assert!(!can_resume_previous(Stage::Recovering, || Err(error)));
        }
    }

    #[test]
    fn reboot_required_resumes_immediately_only_when_candidate_is_verified() {
        assert_eq!(installed_outcome(3010, || true), Ok(InstallOutcome::Installed));
        assert_eq!(installed_outcome(3010, || false), Ok(InstallOutcome::RebootRequired));
        assert_eq!(
            installed_outcome(0, || panic!("not 3010")),
            Ok(InstallOutcome::Installed)
        );
        assert_eq!(installed_outcome(1618, || panic!("not 3010")), Ok(InstallOutcome::Busy));
        assert_eq!(installed_outcome(1603, || panic!("not 3010")), Err(Error::Transaction));
    }

    #[test]
    fn worker_launch_failure_reaps_child_and_releases_transferred_lock() {
        use std::os::windows::{fs::OpenOptionsExt, io::IntoRawHandle};

        struct TestChild {
            process: Handle,
        }
        impl Drop for TestChild {
            fn drop(&mut self) {
                // SAFETY: pinned handle to our own fixture child. Clean up even
                // if a regression leaves it suspended and an assertion panics.
                unsafe {
                    TerminateProcess(self.process.0, 1);
                    WaitForSingleObject(self.process.0, INFINITE);
                }
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("maintenance.lock");
        let file = std::fs::File::options()
            .create_new(true)
            .write(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let lock = Handle(file.into_raw_handle());
        let mut child = None;
        let exe = system_dir().unwrap().join("cmd.exe");
        let result = launch_worker(&exe, "/d /c exit 37", &lock, |pid, _, remote_lock| {
            // SAFETY: launch_worker pins this newly created, suspended process.
            let process =
                Handle::new(unsafe { OpenProcess(PROCESS_DUP_HANDLE | PROCESS_TERMINATE | SYNCHRONIZE, 0, pid) })
                    .unwrap();
            let child = child.insert(TestChild { process });
            let mut copy = ptr::null_mut();
            // SAFETY: pin the duplicate recorded for this worker to check object identity.
            unsafe {
                check(DuplicateHandle(
                    child.process.0,
                    remote_lock as HANDLE,
                    GetCurrentProcess(),
                    &mut copy,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                ))
                .unwrap();
                let copy = Handle(copy);
                assert_ne!(CompareObjectHandles(lock.0, copy.0), 0);
            }
            Err(Error::Storage)
        });
        assert_eq!(result.unwrap_err(), Error::Storage);
        let child = child.unwrap();
        // SAFETY: nonblocking query on our pinned fixture process.
        assert_eq!(unsafe { WaitForSingleObject(child.process.0, 0) }, WAIT_OBJECT_0);
        drop(lock);
        let reopened = std::fs::File::options().write(true).share_mode(0).open(path).unwrap();
        let lock = Handle(reopened.into_raw_handle());
        let next = TestChild {
            process: launch_worker(&exe, "/d /c exit 37", &lock, |_, _, _| Ok(())).unwrap(),
        };
        // SAFETY: the fixture just exits with a known code. Verify it survived
        // the successful launch dropping the service's last job handle.
        unsafe {
            assert_eq!(WaitForSingleObject(next.process.0, INFINITE), WAIT_OBJECT_0);
            let mut code = 0;
            check(GetExitCodeProcess(next.process.0, &mut code)).unwrap();
            assert_eq!(code, 37);
        }
    }

    // Plan is unchanged across the 0.3.3/0.3.4/0.3.5 release commits.
    // Keep the old strict reader here, rather than approximating a field list.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyPlan {
        schema: u32,
        #[serde(default)]
        local: bool,
        #[serde(default = "yes")]
        rollback_package: bool,
        transaction: String,
        candidate: Release,
        previous: Release,
        candidate_inventory: msi::Inventory,
        previous_inventory: msi::Inventory,
        sessions: Vec<Session>,
        reboot_marker_armed: bool,
        lock_handle: String,
        worker_pid: u32,
        worker_created_filetime: String,
        worker_sha256: String,
    }
    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyPlan036 {
        schema: u32,
        #[serde(default)]
        local: bool,
        #[serde(default = "yes")]
        rollback_package: bool,
        transaction: String,
        /// Catalog the candidate was selected from; local plans have none.
        #[serde(default)]
        channel: Channel,
        candidate: Release,
        previous: Release,
        candidate_inventory: msi::Inventory,
        previous_inventory: msi::Inventory,
        sessions: Vec<Session>,
        reboot_marker_armed: bool,
        lock_handle: String,
        worker_pid: u32,
        worker_created_filetime: String,
        worker_sha256: String,
    }
    #[test]
    fn relaunch_preserves_all_released_strict_plan_readers() {
        use super::super::test_catalog as fixture;
        let catalog = fixture::verified(&fixture::payload(), Channel::Beta).unwrap();
        let release = transaction_release(&catalog.catalog().releases[0]).unwrap();
        let inventory = msi::Inventory {
            product_code: "{01234567-89AB-CDEF-0123-456789ABCDEF}".into(),
            build: release.build,
            hashes: BTreeMap::new(),
        };
        let legacy = LegacyPlan {
            schema: 1,
            local: false,
            rollback_package: true,
            transaction: "a".repeat(32),
            candidate: release.clone(),
            previous: release,
            candidate_inventory: inventory.clone(),
            previous_inventory: inventory,
            sessions: vec![],
            reboot_marker_armed: false,
            lock_handle: "0000000000000001".into(),
            worker_pid: 1,
            worker_created_filetime: "0000000000000002".into(),
            worker_sha256: "b".repeat(64),
        };
        let old = serde_json::to_value(legacy).unwrap();
        for version in ["0.3.3", "0.3.4", "0.3.5", "0.3.6"] {
            let mut original = old.clone();
            if version == "0.3.6" {
                original["channel"] = serde_json::json!("stable");
            }
            let bytes = serde_json::to_vec(&original).unwrap();
            let mut plan: Plan = feed::strict_json(&bytes).unwrap();
            plan.lock_handle = "0000000000000003".into();
            plan.worker_pid = 4;
            plan.worker_created_filetime = "0000000000000005".into();
            let rewritten = relaunch_plan(&bytes, &plan).unwrap();
            if version == "0.3.6" {
                feed::strict_json::<LegacyPlan036>(&rewritten).unwrap();
            } else {
                feed::strict_json::<LegacyPlan>(&rewritten).unwrap();
            }
            let mut actual: serde_json::Value = serde_json::from_slice(&rewritten).unwrap();
            for key in ["lock_handle", "worker_pid", "worker_created_filetime"] {
                actual[key] = original[key].clone();
            }
            assert_eq!(actual, original, "{version}");
            // A typed reserialization reproduces the actual old-reader failure.
            if version != "0.3.6" {
                assert!(feed::strict_json::<LegacyPlan>(&serde_json::to_vec(&plan).unwrap()).is_err());
            }
        }
    }
    #[test]
    fn local_package_pins_do_not_confer_manifest_authority() {
        let local = PackageTrust::Local(LocalRoots {
            signer_spki_sha256: vec!["a".repeat(64)],
        });
        assert_eq!(local.pins(), ["a".repeat(64)]);
        assert!(matches!(local.feed(), Err(Error::Policy)));
    }
    #[test]
    fn install_reverifies_that_the_stored_catalog_still_routes_to_the_candidate() {
        use super::super::test_catalog as fixture;
        let public = fixture::public();
        let trust = fixture::trust(&public);
        let catalog = fixture::verified(&fixture::payload(), Channel::Beta).unwrap();
        let release =
            |build| transaction_release(catalog.catalog().releases.iter().find(|r| r.build == build).unwrap()).unwrap();
        let inventory = |build| msi::Inventory {
            product_code: "{01234567-89AB-CDEF-0123-456789ABCDEF}".into(),
            build,
            hashes: BTreeMap::new(),
        };
        let plan = |candidate| Plan {
            schema: 1,
            local: false,
            rollback_package: true,
            transaction: "0".repeat(32),
            channel: Channel::Beta,
            candidate: release(candidate),
            previous: release(305001),
            candidate_inventory: inventory(candidate),
            previous_inventory: inventory(305001),
            sessions: vec![],
            reboot_marker_armed: false,
            lock_handle: String::new(),
            worker_pid: 0,
            worker_created_filetime: String::new(),
            worker_sha256: String::new(),
        };
        let bytes = fixture::envelope(&fixture::payload());
        let admits = |bytes: &[u8], plan: &Plan, machine: &MachinePolicy| {
            catalog_admits(bytes, &trust, plan, machine, 26200, fixture::NOW)
        };
        let machine = MachinePolicy::default();
        assert_eq!(admits(&bytes, &plan(307001), &machine), Ok(()));
        // The catalog routes this installation to another build.
        assert_eq!(admits(&bytes, &plan(306002), &machine), Err(Error::Policy));
        // Recheck the same selection mode: a marked higher build must
        // neither block automatic installation nor lose its own admission.
        let mut marked = fixture::payload();
        marked["releases"][2]["minimumUpdaterSchema"] = serde_json::json!(1003);
        let marked_bytes = fixture::envelope(&marked);
        assert_eq!(admits(&marked_bytes, &plan(306002), &machine), Ok(()));
        let mut requested = plan(307001);
        requested.candidate.minimum_updater_schema = 1003;
        assert_eq!(admits(&marked_bytes, &requested, &machine), Ok(()));
        assert_eq!(admits(&marked_bytes, &plan(307001), &machine), Err(Error::Policy));
        let mut stable = plan(307001);
        stable.channel = Channel::Stable;
        assert_eq!(admits(&bytes, &stable, &machine), Err(Error::Policy));
        let mut quarantined = MachinePolicy::default();
        quarantined.quarantine.insert(307001);
        assert_eq!(admits(&bytes, &plan(307001), &quarantined), Err(Error::Policy));
        let mut newer = MachinePolicy::default();
        newer.watermarks.insert(
            catalog_watermark(Channel::Beta),
            feed::Watermark {
                sequence: 6,
                payload_sha256: String::new(),
                last_verified_unix: 0,
            },
        );
        assert_eq!(admits(&bytes, &plan(307001), &newer), Err(Error::Replay));
        let mut manual = fixture::payload();
        manual["rules"] = serde_json::json!([{"installed":[0,2147483647],"kind":"manual","target":"latest"}]);
        assert_eq!(
            admits(&fixture::envelope(&manual), &plan(307001), &machine),
            Err(Error::Policy)
        );
    }
    #[test]
    fn committed_candidate_inventory_survives_for_rollback_without_another_msi_inspection() {
        let fixture = tempfile::tempdir().unwrap();
        let manifest: serde_json::Value = serde_json::from_slice(include_bytes!("notes-loopback-test.json")).unwrap();
        let decoded = STANDARD.decode(manifest["payload"].as_str().unwrap()).unwrap();
        let feed: feed::Manifest = serde_json::from_slice(&decoded).unwrap();
        let release = &feed.releases[0];
        let inventory = msi::Inventory {
            product_code: "{01234567-89AB-CDEF-0123-456789ABCDEF}".into(),
            build: release.build,
            hashes: BTreeMap::from([("oink.exe".into(), "a".repeat(64))]),
        };
        cache_verified_metadata(fixture.path(), release, &inventory, |path, bytes| {
            std::fs::write(path, bytes).map_err(|_| Error::Storage)
        })
        .unwrap();
        let saved: msi::Inventory =
            serde_json::from_slice(&std::fs::read(fixture.path().join("inventory.json")).unwrap()).unwrap();
        assert_eq!(saved.build, inventory.build);
        assert_eq!(saved.product_code, inventory.product_code);
        assert_eq!(saved.hashes, inventory.hashes);
    }
    #[test]
    fn completed_cleanup_reclaims_all_boot_markers_without_touching_other_registry_state() {
        let fixture = tempfile::tempdir().unwrap();
        let parent = format!(
            r"Software\OinkUpdateRetentionTest-{}",
            fixture.path().file_name().unwrap().to_str().unwrap()
        );
        let create = |suffix: &str| {
            let mut key = ptr::null_mut();
            // SAFETY: private HKCU test fixture only; no product/system keys.
            let code = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    wide(&format!(r"{parent}\{suffix}")).as_ptr(),
                    0,
                    ptr::null(),
                    REG_OPTION_VOLATILE,
                    KEY_ALL_ACCESS,
                    ptr::null(),
                    &mut key,
                    ptr::null_mut(),
                )
            };
            assert_eq!(code, 0);
            // SAFETY: owned fixture handle.
            unsafe {
                RegCloseKey(key);
            }
        };
        create("Unrelated");
        create(r"UpdateBoot\0123456789abcdef0123456789abcdef");
        create(r"UpdateBoot\fedcba9876543210fedcba9876543210");
        clear_boot_markers(HKEY_CURRENT_USER, &parent).unwrap();
        clear_boot_markers(HKEY_CURRENT_USER, &parent).unwrap();
        let mut key = ptr::null_mut();
        // SAFETY: read-only queries of this test's own registry keys.
        unsafe {
            assert_eq!(
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    wide(&format!(r"{parent}\UpdateBoot")).as_ptr(),
                    0,
                    KEY_READ,
                    &mut key
                ),
                ERROR_FILE_NOT_FOUND
            );
            assert_eq!(
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    wide(&format!(r"{parent}\Unrelated")).as_ptr(),
                    0,
                    KEY_READ,
                    &mut key
                ),
                0
            );
            RegCloseKey(key);
            assert_eq!(RegDeleteTreeW(HKEY_CURRENT_USER, wide(&parent).as_ptr()), 0);
        }
    }
    #[test]
    fn completed_cleanup_removes_download_duplicate_and_preserves_cached_rollback_and_result() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        for directory in ["downloads", "cache/31", "cache/32"] {
            std::fs::create_dir_all(root.join(directory)).unwrap();
        }
        for file in [
            "downloads/candidate.msi",
            "downloads/candidate.new",
            "cache/31/package.msi",
            "cache/32/package.msi",
            "last-result.json",
            "policy.json",
            "msi-authorization.json",
            "pending.json",
        ] {
            std::fs::write(root.join(file), b"isolated fixture, never installed").unwrap();
        }
        // Exercise production deletion, replacing only its fixed-root/ACL open
        // with an ordinary fixture read. No installed files are accessed.
        remove_completed_files(root, |path| std::fs::File::open(path)).unwrap();
        assert!(!root.join("downloads/candidate.msi").exists());
        assert!(!root.join("downloads/candidate.new").exists());
        assert!(!root.join("pending.json").exists());
        assert!(!root.join("msi-authorization.json").exists());
        for file in [
            "cache/31/package.msi",
            "cache/32/package.msi",
            "last-result.json",
            "policy.json",
        ] {
            assert!(root.join(file).exists(), "{file}");
        }
        remove_completed_files(root, |path| std::fs::File::open(path)).unwrap();
    }
    #[test]
    fn cleanup_keeps_pending_recovery_if_the_download_cannot_be_removed() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path();
        std::fs::create_dir(root.join("downloads")).unwrap();
        std::fs::write(root.join("downloads/candidate.msi"), b"download").unwrap();
        std::fs::write(root.join("pending.json"), b"terminal recovery").unwrap();
        assert_eq!(
            remove_completed_files(root, |_| Err(std::io::ErrorKind::PermissionDenied.into())),
            Err(Error::Storage)
        );
        assert!(root.join("pending.json").exists());
    }
    #[test]
    fn recovery_task_definition_is_accepted_by_native_scheduler() {
        let directory = Path::new(r"C:\Program Files\Oink\maintenance\transactions\0123456789abcdef0123456789abcdef");
        let xml = recovery_task_xml("0123456789abcdef0123456789abcdef", directory).unwrap();
        super::super::task::validate_definition(&xml).unwrap();
    }
    #[test]
    fn same_product_recovery_never_uninstalls_user_data() {
        assert_eq!(restore_package("old", "old", true), Ok(RestorePackage::RepairInPlace));
        assert_eq!(restore_package("old", "new", true), Ok(RestorePackage::ReplaceProduct));
        assert_eq!(restore_package("old", "old", false), Err(Error::RepairRequired));
        assert_eq!(restore_package("old", "new", false), Err(Error::RepairRequired));
    }
    #[test]
    fn release_source_is_a_fixed_leaf_even_for_legacy_inhouse_versions() {
        for version in ["0.3.7", "0.3.8-inhouse.13", "0.3.8-inhouse.00001234"] {
            assert_eq!(
                release_name(version).unwrap(),
                format!("Oink-{version}-windows-x64.msi")
            );
        }
        for version in [
            "",
            "../x",
            r"..\x",
            r"C:\x",
            "x:stream",
            "x?y",
            "a\0b",
            &"1".repeat(256),
        ] {
            assert_eq!(release_name(version), Err(Error::Metadata));
        }
    }
    #[test]
    fn source_migration_requires_the_installed_committed_package() {
        let hash = "b".repeat(64);
        for old in [307005, 308010, 308013] {
            let mut journal = Journal::new("a".repeat(32), old, 308014, hash.clone()).unwrap();
            assert!(!source_commit(&journal, 308014, &hash));
            journal.stage = Stage::Committed;
            assert!(source_commit(&journal, 308014, &hash));
            assert!(!source_commit(&journal, 308015, &hash));
            assert!(!source_commit(&journal, 308014, &"c".repeat(64)));
        }
    }
    #[test]
    fn repair_registers_the_directory_before_switching_the_name() {
        let path = Path::new(r"C:\Oink\cache\308014\Oink-0.3.8-inhouse.14-windows-x64.msi");
        let mut calls = Vec::new();
        register_source(path, |key, value| {
            calls.push((key.to_string(), value.to_string()));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                ("LastUsedSource".to_string(), r"C:\Oink\cache\308014\".to_string()),
                (
                    "PackageName".to_string(),
                    "Oink-0.3.8-inhouse.14-windows-x64.msi".to_string()
                ),
            ]
        );
        assert_eq!(
            register_source(path, |key, _| {
                assert_eq!(key, "LastUsedSource");
                Err(Error::Storage)
            }),
            Err(Error::Storage)
        );
    }
    #[test]
    fn installer_has_only_quiet_no_restart_and_protected_verbose_log_arguments() {
        let package =
            Path::new(r"C:\Program Files\Oink\maintenance\cache\308014\Oink-0.3.8-inhouse.14-windows-x64.msi");
        let log = PathBuf::from(r"C:\Program Files\Oink\maintenance\transactions\test\install.log");
        let arguments = msi_arguments("/i", package.as_os_str(), &log);
        assert_eq!(
            arguments,
            [
                "/i".as_ref(),
                package.as_os_str(),
                "/qn".as_ref(),
                "/norestart".as_ref(),
                "/L*v!".as_ref(),
                log.as_os_str()
            ]
        );
        assert_eq!(outcome(0), Ok(InstallOutcome::Installed));
        assert_eq!(outcome(3010), Ok(InstallOutcome::RebootRequired));
        assert_eq!(outcome(1618), Ok(InstallOutcome::Busy));
        assert_eq!(outcome(1603), Err(Error::Transaction));
    }
}
