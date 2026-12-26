//! Fixed SYSTEM recovery task with native readback and a registry durability boundary.
use oink_update::Error;
use windows::{
    Win32::System::{Com::*, TaskScheduler::*, Variant::VARIANT},
    core::BSTR,
};
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: pairs one successful CoInitializeEx on this same worker thread.
        unsafe {
            CoUninitialize();
        }
    }
}
fn with_service<T>(f: impl FnOnce(&ITaskService) -> Result<T, Error>) -> Result<T, Error> {
    // SAFETY: updater workers use a dedicated ordinary thread, no COM objects cross it.
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() }.map_err(|_| Error::Storage)?;
    let _apartment = Apartment;
    // SAFETY: local Task Scheduler service COM class; no remote machine or credentials.
    let service: ITaskService =
        unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }.map_err(|_| Error::Storage)?;
    let empty = VARIANT::default();
    // SAFETY: default variants mean local machine/current SYSTEM identity.
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }.map_err(|_| Error::Storage)?;
    f(&service)
}
fn with_folder<T>(f: impl FnOnce(&ITaskFolder) -> Result<T, Error>) -> Result<T, Error> {
    with_service(|service| {
        // SAFETY: fixed local root folder, returns an owned interface.
        let folder = unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(|_| Error::Storage)?;
        f(&folder)
    })
}
#[cfg(test)]
pub(super) fn validate_definition(xml: &str) -> Result<(), Error> {
    with_service(|service| {
        // SAFETY: native scheduler parses the XML into a detached definition.
        let definition = unsafe { service.NewTask(0) }.map_err(|_| Error::Storage)?;
        // SAFETY: the owned definition and XML remain live for this call.
        unsafe { definition.SetXmlText(&BSTR::from(xml)) }.map_err(|_| Error::Storage)
    })
}
fn verify_task(folder: &ITaskFolder, name: &BSTR, submitted: &BSTR) -> Result<(), Error> {
    // Open by name through the scheduler independently of RegisterTask's result.
    // The scheduler returns normalized XML. Verify the configured semantics
    // and effective DACL rather than comparing the submitted XML text.
    let readback = || -> windows::core::Result<_> {
        // SAFETY: local interfaces on this thread, with owned XML and DACL.
        unsafe {
            let task = folder.GetTask(name)?;
            Ok((task.Xml()?, task.Enabled()?.as_bool(), task.GetSecurityDescriptor(4)?))
        }
    };
    let (registered, enabled, dacl) = readback().map_err(|error| {
        tracing::error!(%error, "read back registered update recovery task failed");
        Error::Storage
    })?;
    if !enabled || !crate::recovery_task::same_definition(&submitted.to_string(), &registered.to_string())? {
        #[cfg(test)]
        eprintln!("Submitted scheduler XML:\n{submitted}\nRegistered scheduler XML:\n{registered}");
        tracing::error!("registered update recovery task differs from the expected definition");
        return Err(Error::Policy);
    }
    super::protected::system_only_sddl(&dacl.to_string()).map_err(|_| Error::Policy)
}
pub(super) fn register(tx: &str, xml: &str) -> Result<(), Error> {
    register_durable(tx, xml, verify_task, || super::flush_machine_hive("SOFTWARE"))
}
fn register_durable(
    tx: &str,
    xml: &str,
    verify: impl FnOnce(&ITaskFolder, &BSTR, &BSTR) -> Result<(), Error>,
    flush: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    if !super::valid_transaction(tx) {
        return Err(Error::Policy);
    }
    with_folder(|folder| {
        let name = BSTR::from(format!("OinkUpdate-{tx}"));
        let xml = BSTR::from(xml);
        let user = VARIANT::from("S-1-5-18");
        let security = VARIANT::from("O:SYG:SYD:P(A;;GA;;;SY)");
        // SAFETY: XML is generated only from fixed worker action + validated hex tx;
        // SYSTEM principal and explicit SYSTEM-only execution/control DACL.
        unsafe {
            folder.RegisterTask(
                &name,
                &xml,
                TASK_CREATE_OR_UPDATE.0,
                &user,
                &VARIANT::default(),
                TASK_LOGON_SERVICE_ACCOUNT,
                &security,
            )
        }
        .map_err(|error| {
            tracing::error!(%error, "register update recovery task failed");
            Error::Storage
        })?;
        verify(folder, &name, &xml)?;
        // Task Scheduler may acknowledge registration while its TaskCache changes
        // are still in the SOFTWARE hive's lazy-write cache. The protected task.xml
        // is a diagnostic copy and cannot make the Scheduler registration durable.
        flush()
    })
}
pub(super) fn remove(tx: &str) -> Result<(), Error> {
    if !super::valid_transaction(tx) {
        return Err(Error::Policy);
    }
    with_folder(|folder| {
        // SAFETY: only this fixed transaction's task may be deleted.
        match unsafe { folder.DeleteTask(&BSTR::from(format!("OinkUpdate-{tx}")), 0) } {
            Ok(()) => Ok(()),
            Err(error) if error.code().0 == 0x80070002u32 as i32 => Ok(()),
            Err(_) => Err(Error::Storage),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    #[ignore = "registers a SYSTEM recovery task and flushes machine hives on a disposable VM"]
    fn native_recovery_registration_checks_readback_and_hive_barrier() {
        super::super::protected::system().unwrap();
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let tx = oink_update::feed::hex(&random);
        // The directory intentionally has no worker, and the task is removed in
        // this test. The XML is the same definition generated by the worker.
        let directory = tempfile::tempdir().unwrap();
        let xml = super::super::worker::recovery_task_xml(&tx, directory.path()).unwrap();
        let name = BSTR::from(format!("OinkUpdate-{tx}"));
        let result = register(&tx, &xml);
        let cleanup = remove(&tx);
        result.unwrap();
        cleanup.unwrap();
        super::super::flush_machine_hive("SYSTEM").unwrap();
        assert_eq!(
            with_folder(|folder| verify_task(folder, &name, &BSTR::from(&xml))),
            Err(Error::Storage)
        );

        let read = Cell::new(false);
        let flushed = Cell::new(false);
        let result = register_durable(
            &tx,
            "invalid task XML",
            |_, _, _| {
                read.set(true);
                Ok(())
            },
            || {
                flushed.set(true);
                Ok(())
            },
        );
        assert_eq!(result, Err(Error::Storage));
        assert!(!read.get() && !flushed.get());

        for (original, altered) in [
            ("worker.exe", "different.exe"),
            ("S-1-5-18", "S-1-5-19"),
            ("BootTrigger", "LogonTrigger"),
            ("<Delay>PT30S</Delay>", "<Delay>PT45S</Delay>"),
        ] {
            // Read the real registered task through COM in each case.
            assert!(xml.contains(original));
            let mismatch = BSTR::from(xml.replace(original, altered));
            let result = register_durable(
                &tx,
                &xml,
                |folder, name, _| verify_task(folder, name, &mismatch),
                || {
                    flushed.set(true);
                    Ok(())
                },
            );
            let cleanup = remove(&tx);
            assert_eq!(result, Err(Error::Policy), "comparison accepted {altered}");
            assert!(!flushed.get());
            cleanup.unwrap();
        }

        let result = register_durable(
            &tx,
            &xml,
            |folder, name, submitted| {
                verify_task(folder, name, submitted)?;
                read.set(true);
                Ok(())
            },
            || {
                assert!(read.get());
                flushed.set(true);
                // Exercise a real Win32 failure at the registry boundary.
                super::super::flush_machine_hive("SOFTWARE\\OinkNonexistentTestHive")
            },
        );
        let cleanup = remove(&tx);
        assert_eq!(result, Err(Error::Storage));
        assert!(flushed.get());
        cleanup.unwrap();
    }
}
