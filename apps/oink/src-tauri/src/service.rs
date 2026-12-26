//! The UI starts the Windows backend once, then follows one IPC subscription.
//! Ending that subscription ends the UI; this module never restarts a crashed backend.
use oink_agent::ipc::ServiceInfo;
use oink_agent::remote::{EventsEnd, RemoteApi};
use std::path::Path;
#[cfg(windows)]
use std::process::Command;
use std::process::ExitCode;
use std::time::{Duration, Instant};

pub const SERVICE_ARG: &str = "--service";
/// SYSTEM pre-login backend, created only by OinkInput on the logon desktop.
pub const PRELOGIN_ARG: &str = "--prelogin";
pub const STOP_SERVICE_ARG: &str = "--stop-service";
pub const STOP_TIMEOUT: Duration = Duration::from_secs(10);
/// Frontend API calls wait asynchronously while the broker retires the old
/// process. Shell menus and Quit remain independent of backend readiness.
#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Starting,
    #[cfg(windows)]
    Waiting(String),
    Finished(Result<(), StartupError>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartupError {
    Detail(String),
    #[cfg(any(windows, test))]
    AwaitingReboot,
}
impl From<String> for StartupError {
    fn from(detail: String) -> Self {
        Self::Detail(detail)
    }
}
impl From<&str> for StartupError {
    fn from(detail: &str) -> Self {
        Self::Detail(detail.into())
    }
}
impl std::fmt::Display for StartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Detail(detail) => f.write_str(detail),
            #[cfg(any(windows, test))]
            Self::AwaitingReboot => f.write_str("awaiting_reboot"),
        }
    }
}
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(untagged)]
pub(crate) enum StartupStatus {
    Text(String),
    #[cfg(any(windows, test))]
    Update {
        #[serde(rename = "updateStage")]
        stage: UpdateStage,
    },
}
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UpdateStage {
    AwaitingReboot,
}
impl From<StartupError> for StartupStatus {
    fn from(error: StartupError) -> Self {
        match error {
            StartupError::Detail(detail) => Self::Text(detail),
            #[cfg(any(windows, test))]
            StartupError::AwaitingReboot => Self::Update {
                stage: UpdateStage::AwaitingReboot,
            },
        }
    }
}
#[derive(Debug)]
pub(crate) struct Startup(
    tokio::sync::watch::Sender<Phase>,
    #[cfg(windows)] std::sync::atomic::AtomicU64,
);
impl Startup {
    pub(crate) fn new(pending: bool) -> Self {
        Self(
            tokio::sync::watch::channel(if pending {
                Phase::Starting
            } else {
                Phase::Finished(Ok(()))
            })
            .0,
            #[cfg(windows)]
            Default::default(),
        )
    }
    pub(crate) fn ready(&self) -> bool {
        matches!(*self.0.borrow(), Phase::Finished(Ok(())))
    }
    #[cfg(any(windows, test))]
    pub(crate) fn finish(&self, result: Result<(), StartupError>) {
        self.0.send_replace(Phase::Finished(result));
    }
    #[cfg(windows)]
    pub(crate) fn waiting(&self, detail: String) {
        self.0.send_if_modified(|phase| {
            let next = Phase::Waiting(detail);
            if *phase == next {
                return false;
            }
            *phase = next;
            true
        });
    }
    pub(crate) async fn status_after(&self, previous: Option<StartupStatus>) -> StartupStatus {
        let mut rx = self.0.subscribe();
        loop {
            let current = match &*rx.borrow_and_update() {
                Phase::Starting => StartupStatus::Text("starting".into()),
                #[cfg(windows)]
                Phase::Waiting(detail) => StartupStatus::Text(detail.clone()),
                Phase::Finished(Ok(())) => StartupStatus::Text("ready".into()),
                Phase::Finished(Err(error)) => error.clone().into(),
            };
            if previous.as_ref() != Some(&current) {
                return current;
            }
            if rx.changed().await.is_err() {
                return StartupStatus::Text("backend_startup_cancelled".into());
            }
        }
    }
    #[cfg(windows)]
    pub(crate) fn session_revision(&self) -> u64 {
        self.1.load(std::sync::atomic::Ordering::Acquire)
    }
    #[cfg(windows)]
    pub(crate) fn session_activated(&self) {
        self.1.fetch_add(1, std::sync::atomic::Ordering::Release);
        self.retry(true);
    }
    #[cfg(windows)]
    pub(crate) fn retry(&self, session_change: bool) {
        self.0.send_if_modified(|state| {
            if let Phase::Finished(Err(StartupError::Detail(error))) = state {
                let allowed = if session_change {
                    error.starts_with("startup_session:")
                } else {
                    [
                        "startup_stopped:",
                        "startup_disabled:",
                        "startup_session:",
                        "backend_exited:",
                    ]
                    .iter()
                    .any(|code| error.starts_with(code))
                        || error == "oink_update_in_progress"
                };
                if allowed {
                    *state = Phase::Starting;
                    return true;
                }
            }
            false
        });
    }

    #[cfg(windows)]
    pub(crate) async fn wait_for_retry(&self, error: StartupError) {
        let reason = match &error {
            StartupError::Detail(detail) => detail
                .split_once(':')
                .and_then(|(code, _)| code.strip_prefix("startup_")),
            StartupError::AwaitingReboot => None,
        };
        if let Some(expected @ ("missing" | "stopped" | "disabled")) = reason {
            let (wake, mut changes) = tokio::sync::watch::channel(());
            // A missing registration needs a database subscription. For a live
            // registration observe both status and start-type changes. Subscribe
            // before querying so creation/start racing this setup is also seen.
            let watch = oink_winsvc::backend::watch_startup(expected == "missing", move || {
                wake.send_replace(());
            });
            // The old service might have been deleted during OpenService or
            // subscription and recreated in the same state before our reread.
            // Reopen in that case: a matching state does not imply a live watch.
            let registration_disappeared = watch
                .as_ref()
                .err()
                .is_some_and(|e| matches!(e.raw_os_error(), Some(1060 | 1072)));
            loop {
                if registration_disappeared
                    || oink_winsvc::backend::startup_reason().is_ok_and(|current| current != expected)
                {
                    self.0.send_if_modified(|state| {
                        if matches!(state, Phase::Finished(Err(old)) if old == &error) {
                            *state = Phase::Starting;
                            return true;
                        }
                        false
                    });
                    return;
                }
                if let Err(e) = &watch {
                    tracing::warn!(%e, "SCM startup notification unavailable");
                    break;
                }
                tokio::select! {
                    _ = self.status_after(Some(error.clone().into())) => return,
                    change = changes.changed() => if change.is_err() {break;},
                }
            }
        }
        self.status_after(Some(error.into())).await;
    }
    pub(crate) async fn wait(&self) -> Result<(), String> {
        let mut state = self.0.subscribe();
        loop {
            if let Phase::Finished(result) = state.borrow().clone() {
                return result.map_err(|error| error.to_string());
            }
            state
                .changed()
                .await
                .map_err(|_| "backend_startup_cancelled".to_owned())?;
        }
    }
}
#[cfg(windows)]
const START_TIMEOUT: Duration = Duration::from_secs(30);

/// 程序入口：按命令行参数选择服务进程、停止服务或界面。返回 `None` 表示运行界面。
pub fn dispatch_args() -> Option<ExitCode> {
    let arg = std::env::args().nth(1)?;
    match arg.as_str() {
        #[cfg(windows)]
        oink_agent::backend::REOPEN_FLAG => {
            if crate::startup_windows::exit_for_servicing() {
                return Some(ExitCode::SUCCESS);
            }
            let result = wait_previous_pair(&oink_foundation::paths::data_dir()).and_then(|()| {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                // Persistent UI command lines stay argument-free, as required by the
                // installation role checks; --reopen belongs only to this waiting entry.
                // A tray started at login carries this marker for its lifetime.
                // Explicit reopen must show the new window even in that case.
                let mut command = Command::new(exe);
                command.env_remove(oink_autostart::LOGIN_LAUNCH_ENV);
                oink_agent::backend::launch::spawn_detached(&mut command)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            });
            Some(match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            })
        }
        #[cfg(windows)]
        SERVICE_ARG => {
            oink_agent::logs::init_service();
            Some(ExitCode::from(oink_agent::host::run_service()))
        }
        // Logging starts inside: its roots are fixed only after the entry checks.
        #[cfg(windows)]
        PRELOGIN_ARG => Some(ExitCode::from(oink_agent::prelogin::run())),
        #[cfg(windows)]
        STOP_SERVICE_ARG => {
            oink_agent::logs::init();
            let dir = oink_foundation::paths::data_dir();
            Some(match oink_agent::host::stop_service(&dir, STOP_TIMEOUT) {
                Ok(true) => ExitCode::SUCCESS,
                Ok(false) => {
                    tracing::error!("service process did not exit within {STOP_TIMEOUT:?}");
                    ExitCode::from(2)
                }
                Err(e) => {
                    tracing::error!("stop service: {e:#}");
                    ExitCode::FAILURE
                }
            })
        }
        _ => None,
    }
}

/// Startup only; a Windows UI requests the SYSTEM launch broker exactly once.
#[cfg(windows)]
pub fn start_once(api: &RemoteApi, mut waiting: impl FnMut(String)) -> Result<(), StartupError> {
    use oink_winsvc::startup_gate::{BOOT_RECOVERY_REMOVED, BOOT_RECOVERY_RUNNING};
    let wait_for_recovery = |waiting: &mut dyn FnMut(String)| match oink_winsvc::startup_gate::boot_recovery() {
        Ok(Some(recovery)) => {
            waiting(BOOT_RECOVERY_RUNNING.into());
            match recovery.wait() {
                Ok(true) => Err(StartupError::from(BOOT_RECOVERY_REMOVED)),
                Ok(false) => Ok(true),
                Err(error) => {
                    tracing::warn!(%error, "could not wait for Windows boot recovery");
                    Ok(false)
                }
            }
        }
        Ok(None) => Ok(false),
        Err(error) => {
            tracing::warn!(%error, "could not inspect Windows boot recovery");
            Ok(false)
        }
    };
    wait_for_recovery(&mut waiting)?;
    let result = start_backend(api, &mut waiting);
    if result.is_err() {
        // A runner can begin after the first probe, including while the
        // already-running broker is processing the authenticated request.
        if wait_for_recovery(&mut waiting)?
            || matches!(&result, Err(StartupError::Detail(code)) if code == BOOT_RECOVERY_RUNNING)
        {
            return start_backend(api, waiting);
        }
    }
    result
}

#[cfg(any(test, windows))]
fn exit_reason(code: u32) -> String {
    use oink_agent::host::{EXIT_BAD_IDENTITY, EXIT_IPC_PUBLICATION};
    if code == u32::from(EXIT_BAD_IDENTITY) {
        format!("startup_identity_file: {code}")
    } else if code == u32::from(EXIT_IPC_PUBLICATION) {
        format!("startup_ipc: {code}")
    } else {
        format!("backend_exited:{code}")
    }
}

#[cfg(windows)]
fn start_backend(api: &RemoteApi, waiting: impl FnMut(String)) -> Result<(), StartupError> {
    if let Some(status) = oink_winsvc::update::installation_startup_status_without_update() {
        return Err(status.into());
    }
    let mut seen_owner = false;
    let launched = match oink_agent::instance::is_running(api.data_dir()) {
        Some(true) => {
            seen_owner = true;
            None
        }
        Some(false) => Some(
            oink_winsvc::backend::start_with_update_stage(api.data_dir(), waiting).map_err(|e| {
                if e.get_ref()
                    .is_some_and(|inner| inner.is::<oink_winsvc::backend::AwaitingReboot>())
                {
                    StartupError::AwaitingReboot
                } else {
                    StartupError::Detail(e.to_string())
                }
            })?,
        ),
        None => return Err("backend_ownership_unavailable".into()),
    };
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Some(process) = &launched
            && let Some(code) = process
                .exit_code()
                .map_err(|e| format!("backend exit query failed: {e}"))?
        {
            return Err(exit_reason(code).into());
        }
        // A process lock proves ownership, not readiness. Bound legacy
        // owners and hung processes by the same existing startup budget.
        let owned = match oink_agent::instance::is_running(api.data_dir()) {
            Some(true) => {
                seen_owner = true;
                true
            }
            Some(false) if seen_owner && launched.is_none() => return Err("backend_unavailable".into()),
            Some(false) if Instant::now() >= deadline => return Err("backend_start_timeout".into()),
            Some(false) => false,
            None => return Err("backend_ownership_unavailable".into()),
        };
        if !owned {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        api.reset_connections();
        match api.hello_with_timeout(Duration::from_millis(100)) {
            Ok(info) if launched.as_ref().is_none_or(|process| process.id() == info.pid) => {
                if launched.is_none()
                    && let Some(status) = oink_winsvc::update::installation_startup_status()
                {
                    return Err(status.into());
                }
                return validate_running_backend(api).map_err(Into::into);
            }
            Ok(info) => return Err(format!("startup_ipc: unexpected backend pid {}", info.pid).into()),
            Err(error) if api.build_mismatch() => return Err(error.to_string().into()),
            Err(error) if Instant::now() >= deadline => return Err(format!("startup_ipc: {error}").into()),
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
fn validate_running_backend(_api: &RemoteApi) -> Result<(), String> {
    #[cfg(windows)]
    {
        use oink_agent::api::AgentApi;
        if _api.status().map_err(|e| e.to_string())?.backend_uiaccess != Some(true) {
            return Err("现有后台没有 UIAccess；请退出后通过 OinkInput 系统服务重新打开".into());
        }
    }
    Ok(())
}

/// An endpoint file is never evidence that a backend process owns this home.
pub fn check_backend_ownership(data_dir: &Path) -> Result<(), String> {
    match oink_agent::instance::is_running(data_dir) {
        Some(true) => Ok(()),
        Some(false) => Err("backend_unavailable".into()),
        None => Err("backend_ownership_unavailable".into()),
    }
}

/// Follows the backend for the UI's lifetime. There is no spawn path here and
/// no reconnect to a backend that went away. The one exception is a backend
/// that is still running and dropped this subscription for falling behind:
/// subscribe again and let `resubscribed` reload every view, as the IPC
/// contract describes. Exiting instead left the user with no UI at all.
pub fn follow(
    api: &RemoteApi,
    connected: impl FnOnce(&ServiceInfo),
    resubscribed: impl Fn(&ServiceInfo),
    ended: impl FnOnce(EventsEnd),
) {
    let mut end = api.follow_events(connected);
    while end == EventsEnd::Lagged {
        tracing::warn!("backend dropped a lagging event subscription; subscribing again");
        end = api.follow_events(&resubscribed);
    }
    ended(end);
}

/// Explicit reopen waits for both roles before creating their replacements.
pub fn wait_previous_pair(data_dir: &Path) -> Result<(), String> {
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        let backend = oink_agent::instance::is_running(data_dir).ok_or("backend_ownership_unavailable")?;
        let ui = oink_agent::instance::is_ui_running(data_dir).ok_or("ui_ownership_unavailable")?;
        if !backend && !ui {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("原有 Oink 进程未退出".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Only a user's interactive token may host WebView2. Administrator launches
/// (including the sole elevated token with UAC disabled) are supported. UIAccess
/// is reserved for the input backend: WebView content never needs its UIPI bypass.
#[cfg(windows)]
pub fn require_normal_user_ui() -> std::io::Result<()> {
    oink_winsvc::backend::require_interactive_ui()
}

#[cfg(test)]
mod startup_wait_tests {
    use super::*;

    #[test]
    fn reports_identity_and_publication_failures_distinctly() {
        assert_eq!(exit_reason(4), "startup_identity_file: 4");
        assert_eq!(exit_reason(5), "startup_ipc: 5");
        assert_eq!(exit_reason(1), "backend_exited:1");
    }
    #[tokio::test]
    async fn pending_handoff_waits_without_reporting_backend_failure_and_wakes_all_requests() {
        let startup = std::sync::Arc::new(Startup::new(true));
        let mut waiting = Vec::new();
        for _ in 0..3 {
            let startup = startup.clone();
            waiting.push(tokio::spawn(async move { startup.wait().await }));
        }
        tokio::task::yield_now().await;
        assert!(!startup.ready());
        assert!(waiting.iter().all(|request| !request.is_finished()));
        startup.finish(Ok(()));
        for request in waiting {
            request.await.unwrap().unwrap();
        }
        assert!(startup.ready());
        startup.wait().await.unwrap();
    }
    #[cfg(windows)]
    #[tokio::test]
    async fn retries_only_proven_rejections_or_an_exited_process() {
        let startup = Startup::new(true);
        startup.finish(Err("startup_session: disconnected".into()));
        startup.retry(true);
        assert_eq!(startup.status_after(None).await, StartupStatus::Text("starting".into()));
        startup.retry(false);
        startup.finish(Err("backend_exited:17".into()));
        startup.retry(true);
        assert_eq!(
            startup.status_after(None).await,
            StartupStatus::Text("backend_exited:17".into())
        );
        startup.retry(false);
        assert_eq!(startup.status_after(None).await, StartupStatus::Text("starting".into()));
        startup.finish(Err("reading launch reply: broken pipe".into()));
        startup.retry(false);
        assert_eq!(startup.wait().await, Err("reading launch reply: broken pipe".into()));
    }
    #[tokio::test]
    async fn start_status_exposes_the_typed_reboot_stage() {
        let startup = Startup::new(true);
        startup.finish(Err("awaiting_reboot".into()));
        assert_eq!(
            serde_json::to_value(startup.status_after(None).await).unwrap(),
            "awaiting_reboot"
        );
        startup.finish(Err(StartupError::AwaitingReboot));
        assert_eq!(
            serde_json::to_value(startup.status_after(None).await).unwrap(),
            serde_json::json!({"updateStage": "awaiting_reboot"})
        );
    }
    #[tokio::test]
    async fn permanent_startup_failure_is_reported_without_losing_an_early_notification() {
        let startup = Startup::new(true);
        startup.finish(Err("launch denied".into()));
        assert_eq!(startup.wait().await, Err("launch denied".into()));
        assert!(!startup.ready());
    }
}
