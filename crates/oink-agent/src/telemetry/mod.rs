//! Per-user owner. Producers get only fixed numeric ingress; the authenticated
//! agent API owns consent. No peer/group protocol or diagnostic records enter here.
mod clipboard;
#[cfg(target_os = "macos")]
mod inbox;
pub mod projections;
use crossbeam_queue::ArrayQueue;
use oink_telemetry::{
    capture::Manifest,
    store::Store,
    transport::{Endpoint, Https},
    *,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Unavailable,
    NumericCapsule,
    AttributedOsReport,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReportStatus {
    pub consent: ReportConsent,
    pub configured: bool,
    pub region: Option<Region>,
    pub queued_performance: u16,
    pub queued_crashes: u16,
    pub delivery_disabled: bool,
    pub rust_crash: Coverage,
    pub native_crash: Coverage,
    pub file_provider: Coverage,
    /// Local IPC only; never part of a telemetry report.
    #[serde(default)]
    pub local_diagnostics_instance: Option<[u8; 12]>,
    #[serde(default)]
    pub local_diagnostics_generation: u64,
}
pub fn fatal_boundary<T>(run: impl FnOnce() -> T) -> T {
    oink_crash::capsule::fatal_boundary(|| {
        let _logs = crate::logs::FlushOnExit;
        run()
    })
}
pub use oink_telemetry::realtime::Stamp;
// The 512 preallocated slots serve performance producers. Native crashes go
// straight to Store. Keep the public submit API lossless for any Report without
// reserving two full stacks in every slot or allocating for performance data.
#[derive(Debug)]
enum QueuedReport {
    Interval(MeasuredInterval),
    Distribution(PerformanceDistribution),
    Crash(Box<SafeCrash>),
}
impl From<Report> for QueuedReport {
    fn from(report: Report) -> Self {
        match report {
            Report::MeasuredInterval(interval) => Self::Interval(interval),
            Report::PerformanceDistribution(distribution) => Self::Distribution(distribution),
            Report::SafeCrash(crash) => Self::Crash(Box::new(crash)),
        }
    }
}
impl QueuedReport {
    fn into_report(self) -> Report {
        match self {
            Self::Interval(interval) => Report::MeasuredInterval(interval),
            Self::Distribution(distribution) => Report::PerformanceDistribution(distribution),
            Self::Crash(crash) => Report::SafeCrash(*crash),
        }
    }
}
#[derive(Debug)]
struct Observation {
    generation: u64,
    at: u64,
    report: QueuedReport,
}
#[derive(Debug)]
pub struct Ingress {
    generation: AtomicU64,
    queue: ArrayQueue<Observation>,
    wake: tokio::sync::Notify,
    pub(crate) build: BuildContext,
    epoch: Instant,
    enabled_us: AtomicU64,
    busy_until_us: AtomicU64,
    realtime: oink_telemetry::realtime::Ring,
}
impl Ingress {
    pub fn generation(&self) -> Option<u64> {
        let v = self.generation.load(Ordering::Acquire);
        (v != 0).then_some(v)
    }
    /// Called only by an existing ordinary statistics owner with observed work.
    pub fn mark_busy(&self) {
        self.busy_until_us
            .store(self.epoch.elapsed().as_micros() as u64 + 2_000_000, Ordering::Release);
    }
    fn busy(&self) -> bool {
        (self.epoch.elapsed().as_micros() as u64) < self.busy_until_us.load(Ordering::Acquire)
    }
    pub fn window_eligible(&self, window_us: u64) -> bool {
        self.generation().is_some()
            && window_us > 0
            && (self.epoch.elapsed().as_micros() as u64).saturating_sub(self.enabled_us.load(Ordering::Acquire))
                >= window_us
    }
    /// Ordinary owners may read the clock here; callbacks use stamp_at instead.
    pub fn stamp(&self) -> Option<Stamp> {
        self.realtime.stamp(Instant::now())
    }
    pub fn stamp_at(&self, at: Instant) -> Option<Stamp> {
        self.realtime.stamp(at)
    }
    pub fn input_stamp_at(&self, at: Instant, lossy: bool) -> Option<Stamp> {
        self.realtime.input_stamp(at, lossy)
    }
    pub fn interval(&self, stamp: Stamp, metric: Metric, end: Instant) {
        self.realtime.record(stamp, metric, end);
    }
    /// Called by existing ordinary statistics owners, never a callback. No extra
    /// telemetry poll timer or wakeup is added to the realtime path.
    pub fn drain_realtime(&self) {
        let current = Instant::now();
        let wall = now();
        while let Some(n) = self.realtime.pop() {
            if self.generation() != Some(n.stamp.generation) {
                continue;
            }
            let Some(age) = current.checked_duration_since(n.stamp.at) else {
                continue;
            };
            let mut context = self.context(n.metric);
            context.transport = n.stamp.transport;
            context.codec = n.stamp.codec;
            self.submit(
                n.stamp.generation,
                wall.saturating_sub(age.as_secs()),
                Report::MeasuredInterval(MeasuredInterval {
                    context,
                    elapsed_us: n.elapsed_us,
                }),
            );
        }
    }
    pub fn context(&self, metric: Metric) -> MeasurementContext {
        MeasurementContext {
            build: self.build,
            metric,
            platform_pair: None,
            network_path: None,
            transport: None,
            codec: None,
        }
    }
    pub fn submit(&self, generation: u64, at: u64, report: Report) {
        if self.generation() != Some(generation) {
            return;
        }
        if self
            .queue
            .push(Observation {
                generation,
                at,
                report: report.into(),
            })
            .is_ok()
        {
            self.wake.notify_one();
        }
    }
}
// A single process-lifetime ingress. OnceLock::get is one acquire load and
// never allocates or waits. The retained Arc prevents callback reclamation races.
static PRODUCER: std::sync::OnceLock<Arc<Ingress>> = std::sync::OnceLock::new();
pub fn producer() -> Option<&'static Ingress> {
    PRODUCER.get().map(Arc::as_ref)
}

#[derive(Debug)]
struct State {
    consent: ReportConsent,
    store: Option<Store>,
}
#[derive(Debug)]
pub struct Owner {
    state: Arc<Mutex<State>>,
    pub ingress: Arc<Ingress>,
    endpoint: Option<Endpoint>,
    manifest: Option<Manifest>,
    dir: PathBuf,
    cancel: tokio::sync::watch::Sender<u64>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    lifecycle: Mutex<()>,
    capture: Mutex<Option<Arc<oink_crash::capsule::Capture>>>,
    #[cfg(target_os = "macos")]
    inbox: Arc<Mutex<Option<inbox::Inbox>>>,
    #[cfg(target_os = "macos")]
    objc_capture: Mutex<Option<oink_crash::objc::ReportCapture>>,
    #[cfg(windows)]
    collector: Mutex<Option<oink_crash::collector::Collector>>,
    #[cfg(windows)]
    local_capture: Mutex<(u64, Option<oink_crash::local::Target>)>,
}
pub(crate) fn packaged_manifest() -> (AppVersion, Option<Manifest>) {
    let version = env!("OINK_RELEASE_VERSION")
        .split(['-', '+'])
        .next()
        .unwrap()
        .split('.')
        .map(str::parse::<u16>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("valid compiled version");
    let expected = AppVersion {
        major: version[0],
        minor: version[1],
        patch: version[2],
        build: env!("OINK_RELEASE_BUILD").parse().expect("valid compiled build"),
    };
    let manifest = std::env::current_exe()
        .ok()
        .and_then(|executable| Manifest::load(&executable, expected, env!("OINK_DIAGNOSTIC_SOURCE_TREE_SHA256")));
    (expected, manifest)
}

mod ui;
pub use ui::UiCapture;

impl Owner {
    pub fn new(data_dir: &Path, consent: ReportConsent) -> Self {
        Self::build(data_dir, consent, true)
    }

    /// No report store, upload endpoint or native crash collector. The Windows
    /// pre-login backend (SYSTEM, before anyone signs in) never reports.
    pub fn offline(data_dir: &Path) -> Self {
        Self::build(data_dir, ReportConsent::default(), false)
    }

    fn build(data_dir: &Path, consent: ReportConsent, online: bool) -> Self {
        let (expected, manifest) = packaged_manifest();
        let manifest = manifest.filter(|_| online);
        let endpoint = manifest.as_ref().and_then(|_| Endpoint::compiled());
        #[cfg(windows)]
        let endpoint = endpoint.filter(|_| oink_crash::collector::allowed_process(std::process::id()));
        let build = BuildContext {
            app_version: expected,
            os_version_class: projections::os_class(),
        };
        let ingress = Arc::new(Ingress {
            generation: AtomicU64::new(0),
            queue: ArrayQueue::new(512),
            wake: tokio::sync::Notify::new(),
            build,
            epoch: Instant::now(),
            enabled_us: AtomicU64::new(0),
            busy_until_us: AtomicU64::new(0),
            realtime: oink_telemetry::realtime::Ring::new(
                512,
                Instant::now(),
                oink_telemetry::sampling::random_below(100).unwrap_or(0) as u8,
            ),
        });
        let dir = data_dir.join("reports");
        let store = if online && (endpoint.is_some() || dir.exists()) {
            Store::open(&dir, consent, now()).ok()
        } else {
            None
        };
        let consent = store.as_ref().map(Store::consent).unwrap_or(consent);
        let (cancel, _) = tokio::sync::watch::channel(consent.generation);
        let owner = Self {
            state: Arc::new(Mutex::new(State { consent, store })),
            ingress,
            endpoint,
            manifest,
            dir,
            cancel,
            task: Mutex::new(None),
            lifecycle: Mutex::new(()),
            capture: Mutex::new(None),
            #[cfg(target_os = "macos")]
            inbox: Arc::new(Mutex::new(None)),
            #[cfg(target_os = "macos")]
            objc_capture: Mutex::new(None),
            #[cfg(windows)]
            collector: Mutex::new(None),
            #[cfg(windows)]
            local_capture: Mutex::new((0, None)),
        };
        if owner.endpoint.is_some() {
            let _ = PRODUCER.set(owner.ingress.clone());
            oink_clipboard::dnd::set_native_timing_enabled(|| producer().is_some_and(|p| p.generation().is_some()));
            oink_clipboard::dnd::set_preparation_observer(projections::drag_preparation);
            oink_clipboard::content::native_read::set_native_read_observer(clipboard::native_read);
            oink_clipboard::timing::set_observer(oink_clipboard::timing::Observer {
                enabled: || producer().is_some_and(|p| p.generation().is_some()),
                record: clipboard::record,
            });
            oink_audio::playback::set_presentation_observer(
                || producer().is_some_and(|p| p.generation().is_some()),
                projections::audio_presentation,
            );
            oink_network::link::timing::set_observer(projections::link_interval);
        }
        owner.start();
        owner
    }
    #[cfg(windows)]
    pub(crate) fn set_local_capture(&self, target: Option<oink_crash::local::Target>, erase_disabled: bool) {
        let _guard = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        let previous = {
            let mut local = self.local_capture.lock().unwrap_or_else(|e| e.into_inner());
            local.0 = local.0.saturating_add(1);
            std::mem::replace(&mut local.1, target.clone())
        };
        // Stop the collector before erasing its local storage on diagnostic disable.
        self.collector.lock().unwrap_or_else(|e| e.into_inner()).take();
        if erase_disabled
            && target.is_none()
            && let Some(previous) = previous
        {
            let _ = std::fs::remove_dir_all(&previous.root);
            if let Some(parent) = previous.root.parent() {
                let _ = std::fs::remove_dir_all(parent.join("crash-ui"));
            }
        }
        let consent = self.state.lock().unwrap_or_else(|e| e.into_inner()).consent;
        self.start_native(consent);
    }
    #[cfg(windows)]
    fn start_native(&self, consent: ReportConsent) {
        let consent = native_consent(consent, self.endpoint.is_some());
        let mut slot = self.collector.lock().unwrap_or_else(|e| e.into_inner());
        slot.take();
        let local = self.local_capture.lock().unwrap_or_else(|e| e.into_inner()).1.clone();
        let Some(manifest) = self.manifest.as_ref() else {
            return;
        };
        if let Ok(executable) = std::env::current_exe()
            && let Some(parent) = executable.parent()
        {
            // Installing the native filter does not arm a panic upload capsule.
            oink_crash::capsule::Capture::install();
            *slot = oink_crash::collector::Collector::start_with_local(
                &parent.join("oink-crash-collector.exe"),
                &self.dir.join("raw"),
                consent,
                projections::crash_build(self.ingress.build, consent),
                manifest,
                Component::Agent,
                local,
            )
            .ok();
        }
    }
    pub fn submit_crash(&self, generation: u64, mut crash: SafeCrash, collected_at: u64) -> Result<()> {
        if !matches!(crash.component, Component::UiRust | Component::UiWebview) {
            return Err(Error::Invalid);
        }
        let manifest = self.manifest.as_ref().ok_or(Error::Disabled)?;
        manifest.project(&mut crash)?;
        let mut state = self.state.lock().map_err(|_| Error::Io)?;
        if !state.consent.granted() || state.consent.generation != generation {
            return Err(Error::Stale);
        }
        state.store.as_mut().ok_or(Error::Disabled)?.observe(
            generation,
            Report::SafeCrash(crash),
            collected_at,
            now(),
        )?;
        self.ingress.wake.notify_one();
        Ok(())
    }
    pub fn status(&self) -> ReportStatus {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let queue = state.store.as_ref().map(Store::status);
        let configured = self.endpoint.is_some();
        #[cfg(windows)]
        let local = self.local_capture.lock().unwrap_or_else(|e| e.into_inner());
        ReportStatus {
            consent: state.consent,
            configured,
            region: self.endpoint.as_ref().map(|e| e.region),
            queued_performance: queue.map_or(0, |q| q.performance),
            queued_crashes: queue.map_or(0, |q| q.crashes),
            delivery_disabled: queue.is_none_or(|q| q.disabled),
            rust_crash: if configured {
                Coverage::NumericCapsule
            } else {
                Coverage::Unavailable
            },
            native_crash: if !configured {
                Coverage::Unavailable
            } else if cfg!(target_os = "macos") {
                Coverage::AttributedOsReport
            } else {
                Coverage::NumericCapsule
            },
            local_diagnostics_instance: {
                #[cfg(windows)]
                {
                    local
                        .1
                        .as_ref()
                        .and_then(|t| oink_crash::local::instance_bytes(&t.instance))
                }
                #[cfg(not(windows))]
                {
                    None
                }
            },
            local_diagnostics_generation: {
                #[cfg(windows)]
                {
                    local.0
                }
                #[cfg(not(windows))]
                {
                    0
                }
            },
            file_provider: Coverage::Unavailable,
        }
    }
    pub fn set(
        &self,
        expected: u64,
        choice: Choice,
        policy: u16,
        persist: impl FnOnce(ReportConsent) -> Result<()>,
    ) -> Result<()> {
        let result = self.set_inner(expected, choice, policy, persist);
        #[cfg(windows)]
        if result.is_err() {
            // A report-consent storage failure closes reporting, but must not
            // silently disable separately enabled local diagnostics capture.
            let _guard = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
            let consent = self.state.lock().unwrap_or_else(|e| e.into_inner()).consent;
            self.start_native(consent);
        }
        result
    }
    fn set_inner(
        &self,
        expected: u64,
        choice: Choice,
        policy: u16,
        persist: impl FnOnce(ReportConsent) -> Result<()>,
    ) -> Result<()> {
        let _lifecycle = self.lifecycle.lock().map_err(|_| Error::Io)?;
        let mut state = self.state.lock().map_err(|_| Error::Io)?;
        let next = state.consent.change(expected, choice, policy)?;
        // Close ingress and cancel before any disk work; opt-out never waits for HTTP.
        self.ingress.generation.store(0, Ordering::Release);
        self.ingress.realtime.disarm();
        self.ingress.realtime.clear();
        self.cancel.send_replace(next.generation);
        if let Some(task) = self.task.lock().map_err(|_| Error::Io)?.take() {
            task.abort();
        }
        if let Some(c) = self.capture.lock().map_err(|_| Error::Io)?.take() {
            c.disarm();
        }
        #[cfg(target_os = "macos")]
        {
            self.inbox.lock().map_err(|_| Error::Io)?.take();
            self.objc_capture.lock().map_err(|_| Error::Io)?.take();
        }
        #[cfg(windows)]
        {
            self.collector.lock().map_err(|_| Error::Io)?.take();
        }
        while self.ingress.queue.pop().is_some() {}
        state.consent = ReportConsent {
            choice: Choice::Denied,
            ..next
        };
        if let Some(store) = &mut state.store {
            store.set_consent(state_consent_off(next))?;
        }
        persist(next)?;
        if let Some(store) = &mut state.store {
            store.set_consent(next)?;
        }
        state.consent = next;
        drop(state);
        self.start();
        #[cfg(target_os = "macos")]
        self.refresh_file_provider();
        Ok(())
    }
    #[cfg(target_os = "macos")]
    pub(crate) fn refresh_file_provider(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.consent.granted() {
            return;
        }
        let consent = state.consent;
        let (Some(root), Some(manifest), Some(store)) = (
            oink_clipboard::file_provider::report_inbox_root(),
            self.manifest.as_ref(),
            state.store.as_mut(),
        ) else {
            return;
        };
        let mut inbox = self.inbox.lock().unwrap_or_else(|e| e.into_inner());
        if inbox.is_none() {
            *inbox = inbox::Inbox::open(&root, consent, manifest, self.ingress.clone(), store).ok();
        }
    }
    fn start(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let consent = state.consent;
        #[cfg(windows)]
        self.start_native(consent);
        if !consent.granted() || state.store.is_none() {
            return;
        }
        let (Some(endpoint), Some(manifest)) = (self.endpoint.clone(), self.manifest.as_ref()) else {
            return;
        };
        let Ok(https) = Https::new(endpoint) else { return };
        self.recover_and_arm(&mut state, consent, manifest);
        self.ingress
            .enabled_us
            .store(self.ingress.epoch.elapsed().as_micros() as u64, Ordering::Release);
        self.ingress.realtime.arm(consent.generation, Instant::now());
        self.ingress.generation.store(consent.generation, Ordering::Release);
        drop(state);
        let shared = self.state.clone();
        let ingress = self.ingress.clone();
        let mut cancel = self.cancel.subscribe();
        #[cfg(target_os = "macos")]
        let inbox = self.inbox.clone();
        #[cfg(target_os = "macos")]
        let manifest = manifest.clone();
        let task = tokio::spawn(async move {
            loop {
                if ingress.generation() != Some(consent.generation) {
                    break;
                }
                let (submission, pending) = {
                    let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(store) = &mut state.store else { break };
                    #[cfg(target_os = "macos")]
                    if let Some(inbox) = inbox.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                        inbox.recover(consent, &manifest, store);
                    }
                    while let Some(observation) = ingress.queue.pop() {
                        let _ = store.observe(
                            observation.generation,
                            observation.report.into_report(),
                            observation.at,
                            now(),
                        );
                    }
                    let _ = store.checkpoint();
                    let next = if ingress.busy() {
                        None
                    } else {
                        store.prepare(consent.generation, now()).ok().flatten()
                    };
                    (next, store.has_work())
                };
                if let Some(submission) = submission {
                    if ingress.generation() != Some(submission.generation) {
                        continue;
                    }
                    let result =
                        tokio::select! {biased; _=cancel.changed()=>break, result=https.send(&submission)=>result};
                    if let Some(store) = &mut shared.lock().unwrap_or_else(|e| e.into_inner()).store {
                        let _ = store.complete(&submission, result);
                    }
                }
                tokio::select! {biased; _=cancel.changed()=>break, _=wait_for_report_batch(&ingress.wake, pending)=>{}}
            }
        });
        *self.task.lock().unwrap_or_else(|e| e.into_inner()) = Some(task);
    }
    fn recover_and_arm(&self, state: &mut State, consent: ReportConsent, manifest: &Manifest) {
        let capsule = self.dir.join("capsules/agent.bin");
        #[cfg(not(windows))]
        let mut recovered = None;
        #[cfg(windows)]
        let mut recovered = oink_crash::staging::recover(&self.dir.join("raw"), consent, manifest)
            .into_iter()
            .next();
        #[cfg(target_os = "macos")]
        {
            let lifetime = self.dir.join("capsules/lifetime.json");
            if let Ok(bytes) = std::fs::read(&lifetime)
                && bytes.len() <= 4096
                && let Ok(lifetime) = serde_json::from_slice::<oink_crash::macos::Lifetime>(&bytes)
                && let Some(home) = std::env::var_os("HOME")
            {
                recovered = oink_crash::macos::recover_with_objc(
                    &PathBuf::from(home).join("Library/Logs/DiagnosticReports"),
                    lifetime,
                    consent,
                    manifest,
                    now(),
                    Some(&self.dir.join("capsules/objc-report.jsonl")),
                );
            }
        }
        if recovered.is_none() {
            recovered =
                oink_crash::capsule::recover(&capsule, consent, manifest, self.ingress.build.os_version_class, now());
        }
        if let Some((crash, at)) = recovered
            && let Some(store) = &mut state.store
        {
            let _ = store.observe(consent.generation, Report::SafeCrash(crash), at, now());
        }
        let build = projections::crash_build(self.ingress.build, consent);
        let capture = oink_crash::capsule::Capture::install();
        if capture
            .arm(&capsule, consent.generation, Component::Agent, build)
            .is_ok()
        {
            *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(capture);
        }
        #[cfg(target_os = "macos")]
        if let Ok(executable) = std::env::current_exe()
            && let Some(id) = oink_crash::macos::executable_uuid(&executable)
            && let Some(image) = manifest
                .images
                .iter()
                .find(|i| i.slot == ImageSlot::Agent && i.debug_id == id)
            && let Some(launched_at) = oink_crash::macos::process_launch(std::process::id())
        {
            let lifetime = oink_crash::macos::Lifetime {
                schema: 1,
                pid: std::process::id(),
                launched_at,
                armed_at: now(),
                generation: consent.generation,
                component: Component::Agent,
                image: ImageSlot::Agent,
                debug_id: image.debug_id,
                build,
            };
            if let Ok(bytes) = serde_json::to_vec(&lifetime)
                && oink_telemetry::store::atomic_write(&self.dir.join("capsules/lifetime.json"), &bytes).is_ok()
            {
                let mut capture = self.objc_capture.lock().unwrap_or_else(|e| e.into_inner());
                capture.take();
                *capture = oink_crash::objc::ReportCapture::start(&self.dir.join("capsules/objc-report.jsonl")).ok();
            }
        }
    }
    pub fn shutdown(&self) {
        let _lifecycle = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.ingress.generation.store(0, Ordering::Release);
        self.ingress.realtime.disarm();
        self.ingress.realtime.clear();
        if let Some(task) = self.task.lock().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
        // Abort schedules cancellation; it does not wait for the task. Taking
        // the store under the same mutex fences any running store operation and
        // leaves a late HTTP completion with no store to mutate. Flush and release
        // it synchronously before returning, even while Owner itself stays alive.
        if !std::thread::panicking() {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut store) = state.store.take() {
                while let Some(observation) = self.ingress.queue.pop() {
                    let _ = store.observe(
                        observation.generation,
                        observation.report.into_report(),
                        observation.at,
                        now(),
                    );
                }
                let _ = store.checkpoint();
            }
        }
        if !std::thread::panicking() {
            if let Some(c) = self.capture.lock().unwrap_or_else(|e| e.into_inner()).take() {
                c.disarm();
            }
            let _ = std::fs::remove_file(self.dir.join("capsules/lifetime.json"));
        }
        #[cfg(target_os = "macos")]
        {
            self.inbox.lock().unwrap_or_else(|e| e.into_inner()).take();
            self.objc_capture.lock().unwrap_or_else(|e| e.into_inner()).take();
            let _ = std::fs::remove_file(self.dir.join("capsules/objc-report.jsonl"));
        }
        #[cfg(windows)]
        {
            self.collector.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
}
async fn wait_for_report_batch(wake: &tokio::sync::Notify, pending: bool) {
    tokio::select! {
        _ = wake.notified() => {},
        _ = tokio::time::sleep(Duration::from_secs(60)), if pending => return,
    }
    // A Notify is a work hint, not a checkpoint boundary. Separate realtime
    // measurements otherwise wake this owner just far enough apart to fsync
    // every packet. Bound batching to one second (not a sliding debounce), and
    // retain the existing bounded ingress. Crash admission and upload budgets
    // are persisted synchronously by Store; only performance draining waits.
    tokio::time::sleep(Duration::from_secs(1)).await;
    // Coalesce hints received during the batch window before draining the queue.
    // A new submission after this point leaves a permit for the next batch.
    let notified = wake.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
}

fn state_consent_off(next: ReportConsent) -> ReportConsent {
    ReportConsent {
        choice: Choice::Denied,
        ..next
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// Native report eligibility shares the configured endpoint gate with admission.
#[cfg(any(windows, test))]
fn native_consent(mut consent: ReportConsent, configured: bool) -> ReportConsent {
    if !configured {
        consent.choice = Choice::Denied;
    }
    consent
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn small_slots_preserve_report_values_and_consent_generation() {
        const { assert!(std::mem::size_of::<Observation>() < std::mem::size_of::<Report>() / 8) };
        let directory = tempfile::tempdir().unwrap();
        let owner = Owner::offline(directory.path());
        let ingress = &owner.ingress;
        assert_eq!(ingress.queue.capacity(), 512);
        let context = ingress.context(Metric::InputQueueWaitWindowMax);
        for report in [
            Report::MeasuredInterval(MeasuredInterval {
                context,
                elapsed_us: 123,
            }),
            Report::PerformanceDistribution(PerformanceDistribution {
                context,
                histogram: HistogramSchema::Duration14,
                bins: [1; 14],
                sample_count: 14,
                missing: 1,
                saturated: false,
                window_us: Some(1000),
                seal_us: 100,
            }),
            Report::SafeCrash(SafeCrash::empty(
                ingress.build,
                Component::Agent,
                CrashKind::RustPanic,
                ExceptionClass::Panic,
            )),
        ] {
            ingress.submit(1, 42, report.clone());
            assert!(ingress.queue.is_empty());
            ingress.generation.store(1, Ordering::Release);
            ingress.submit(1, 42, report.clone());
            ingress.generation.store(0, Ordering::Release);
            ingress.submit(1, 42, report.clone());
            let observation = ingress.queue.pop().unwrap();
            assert_eq!((observation.generation, observation.at), (1, 42));
            assert_eq!(observation.report.into_report(), report);
            assert!(ingress.queue.is_empty());
        }
    }

    #[test]
    fn audio_profile_context_survives_distribution_and_realtime_handoff() {
        use oink_audio::negotiation::Profile;
        let directory = tempfile::tempdir().unwrap();
        let owner = Owner::new(directory.path(), ReportConsent::default());
        let ingress = &owner.ingress;
        ingress.generation.store(1, Ordering::Release);
        let at = Instant::now();
        ingress.realtime.arm(1, at);
        for (profile, codec) in [
            (Profile::Opus5ms, Codec::Opus5ms),
            (Profile::Opus20ms, Codec::Opus20ms),
            (Profile::Pcm16_2p5ms, Codec::Pcm16_2p5ms),
            (Profile::Pcm24 { sample_rate: 44100 }, Codec::Pcm),
            (Profile::Pcm24 { sample_rate: 192000 }, Codec::Pcm),
        ] {
            assert_eq!(projections::audio_codec(profile), codec);
            for metric in [
                Metric::AudioBuffered {
                    stage: AudioStage::Total,
                },
                Metric::AudioReportedOutputLatency,
            ] {
                projections::audio_distribution_value(ingress, 1, metric, profile, 100);
                let report = ingress.queue.pop().unwrap().report.into_report();
                assert_eq!(report.context().unwrap().codec, Some(codec));
                report.validate().unwrap();
            }
            for metric in [Metric::AudioReceiveDispatch, Metric::AudioDispatchInsert] {
                projections::audio_histogram_for(ingress, metric, profile, [1; 8], 1);
                let report = ingress.queue.pop().unwrap().report.into_report();
                assert_eq!(report.context().unwrap().codec, Some(codec));
                report.validate().unwrap();
            }
            let mut stamp = ingress.stamp_at(at).unwrap();
            stamp.codec = Some(codec);
            ingress.interval(
                stamp,
                Metric::AudioPushToPresentationEstimate,
                at + Duration::from_micros(100),
            );
            ingress.drain_realtime();
            assert_eq!(
                ingress
                    .queue
                    .pop()
                    .unwrap()
                    .report
                    .into_report()
                    .context()
                    .unwrap()
                    .codec,
                Some(codec)
            );
        }
    }

    #[test]
    fn unconfigured_native_capture_cannot_inherit_a_stored_report_grant() {
        let grant = ReportConsent {
            choice: Choice::Granted,
            policy_version: POLICY_VERSION,
            generation: 7,
        };
        assert!(!native_consent(grant, false).granted());
        assert_eq!(native_consent(grant, true), grant);
    }
    #[test]
    fn shutdown_persists_performance_waiting_in_the_batch_window() {
        let directory = tempfile::tempdir().unwrap();
        let owner = Owner::new(directory.path(), ReportConsent::default());
        let consent = ReportConsent {
            choice: Choice::Granted,
            policy_version: POLICY_VERSION,
            generation: 1,
        };
        let mut state = owner.state.lock().unwrap();
        state.consent = consent;
        state.store = Some(Store::open(&owner.dir, consent, now()).unwrap());
        drop(state);
        owner
            .ingress
            .queue
            .push(Observation {
                generation: 1,
                at: now(),
                report: QueuedReport::Interval(MeasuredInterval {
                    context: owner.ingress.context(Metric::AudioPushToPresentationEstimate),
                    elapsed_us: 1000,
                }),
            })
            .unwrap();
        // Cancellation cannot be polled on this runtime during synchronous
        // shutdown. A task retaining State must not retain its writer lease.
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let shared = owner.state.clone();
        *owner.task.lock().unwrap() = Some(runtime.spawn(async move {
            std::future::pending::<()>().await;
            drop(shared);
        }));
        owner.shutdown();
        let restored = Store::open(&owner.dir, consent, now()).unwrap();
        assert!(
            restored.has_work(),
            "normal shutdown must not discard the pending performance batch"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn performance_arrivals_form_one_bounded_batch_without_an_idle_timer() {
        let wake = Arc::new(tokio::sync::Notify::new());
        let task = tokio::spawn({
            let wake = wake.clone();
            async move { wait_for_report_batch(&wake, false).await }
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert!(!task.is_finished(), "no periodic work with an empty queue");
        wake.notify_one();
        tokio::task::yield_now().await;
        for _ in 0..99 {
            tokio::time::advance(Duration::from_millis(10)).await;
            wake.notify_one();
            tokio::task::yield_now().await;
            assert!(
                !task.is_finished(),
                "individual measurements must not fsync a checkpoint"
            );
        }
        tokio::time::advance(Duration::from_millis(10)).await;
        tokio::task::yield_now().await;
        assert!(
            task.is_finished(),
            "continuous arrivals cannot postpone the bounded batch"
        );
        task.await.unwrap();
    }

    #[test]
    fn consent_is_default_off_stale_updates_fail_and_disk_failure_stays_off() {
        // These builds deliberately have no vendor configuration.
        if Endpoint::compiled().is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let owner = Owner::new(dir.path(), ReportConsent::default());
        assert!(!owner.status().configured);
        assert_eq!(owner.status().consent.choice, Choice::Unasked);
        assert!(owner.ingress.generation().is_none());
        owner.set(0, Choice::Granted, POLICY_VERSION, |_| Ok(())).unwrap();
        assert_eq!(owner.status().consent.generation, 1);
        assert!(owner.ingress.generation().is_none());
        assert!(owner.task.lock().unwrap().is_none());
        assert_eq!(
            owner.set(0, Choice::Denied, POLICY_VERSION, |_| panic!("stale callback")),
            Err(Error::Stale)
        );
        assert_eq!(
            owner.set(1, Choice::Granted, POLICY_VERSION, |_| Err(Error::Io)),
            Err(Error::Io)
        );
        assert_eq!(owner.status().consent.choice, Choice::Denied);
        assert!(owner.ingress.generation().is_none());
        assert!(!dir.path().join("reports").exists());
    }
    #[test]
    fn local_settings_never_infer_a_grant_from_missing_corrupt_or_old_policy() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::AgentConfig::load_from(dir.path()).unwrap();
        config.save().unwrap();
        let baseline: serde_json::Value =
            serde_json::from_slice(&std::fs::read(config.settings_path()).unwrap()).unwrap();
        for reports in [
            serde_json::json!(null),
            serde_json::json!({"choice":"granted"}),
            serde_json::json!({"choice":"granted","policy_version":2,"generation":1}),
            serde_json::json!({"choice":"granted","policy_version":3,"generation":0}),
            serde_json::json!({"choice":"granted","policy_version":3,"generation":"corrupt"}),
            serde_json::json!({"choice":"granted","policy_version":3,"generation":1,"extra":"unknown"}),
        ] {
            std::fs::write(
                dir.path().join(crate::config::SETTINGS_FILE),
                serde_json::to_vec(&{
                    let mut value = baseline.clone();
                    value["local"]["reports"] = reports;
                    value
                })
                .unwrap(),
            )
            .unwrap();
            assert!(
                !crate::config::AgentConfig::load_from(dir.path())
                    .unwrap()
                    .settings
                    .reports
                    .granted()
            );
        }
    }

    #[test]
    fn concurrent_consent_updates_admit_only_one_expected_generation() {
        if Endpoint::compiled().is_some() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner::new(dir.path(), ReportConsent::default()));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let owner = owner.clone();
                std::thread::spawn(move || owner.set(0, Choice::Denied, POLICY_VERSION, |_| Ok(())))
            })
            .collect();
        let successful = threads
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(Result::is_ok)
            .count();
        assert_eq!(successful, 1);
        assert_eq!(owner.status().consent.generation, 1);
    }
}
