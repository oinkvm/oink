//! Work is keyed by delivery. Native callbacks only enqueue changes, never do I/O.
use super::*;
use std::sync::Condvar;

const HOUR: Duration = Duration::from_secs(3600);
const PROGRESS: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Changes {
    pub full: bool,
    pub policy: bool,
    pub flush: bool,
    pub abandoned: bool,
    pub batches: HashSet<u64>,
    pub slots: HashSet<(u64, usize)>,
    pub paths: HashSet<PathBuf>,
    /// Startup discovery already read these native identities. Use its data
    /// once, provided the path still matches after restore.
    pub discovered: HashMap<(u64, usize), (PathBuf, i64, u64)>,
    pub rewatch: bool,
}

impl Changes {
    fn empty(&self) -> bool {
        !self.full
            && !self.policy
            && !self.flush
            && !self.abandoned
            && !self.rewatch
            && self.batches.is_empty()
            && self.slots.is_empty()
            && self.paths.is_empty()
    }
}

#[derive(Default)]
struct Schedule {
    ready: Changes,
    retry: Changes,
    retry_at: Option<Instant>,
    policy: Option<Instant>,
    expiry: HashMap<u64, Instant>,
    after_download: HashMap<u64, HashSet<PathBuf>>,
    progress: Option<Instant>,
    stop: bool,
}

#[derive(Default)]
pub(super) struct Queue {
    state: Mutex<Schedule>,
    wake: Condvar,
    progress: Condvar,
}
impl Queue {
    pub(super) fn configure(&self, now: Instant) {
        self.state.lock().unwrap().policy = (crate::received::setting().days() != 0).then_some(now + HOUR);
        self.wake.notify_one();
    }
    pub(super) fn change(&self, update: impl FnOnce(&mut Changes)) {
        update(&mut self.state.lock().unwrap().ready);
        self.wake.notify_one();
    }
    pub(super) fn retry(&self, update: impl FnOnce(&mut Changes)) {
        let mut state = self.state.lock().unwrap();
        state.retry_at.get_or_insert_with(|| Instant::now() + RETRY);
        update(&mut state.retry);
        self.wake.notify_one();
    }
    pub(super) fn expire(&self, id: u64, created: Instant) {
        self.state
            .lock()
            .unwrap()
            .expiry
            .insert(id, created + Duration::from_secs(cloud_files::RETENTION_SECS));
        self.wake.notify_one();
    }
    pub(super) fn after_download(&self, id: u64, path: PathBuf) {
        self.state
            .lock()
            .unwrap()
            .after_download
            .entry(id)
            .or_default()
            .insert(path);
    }
    pub(super) fn forget(&self, id: u64) {
        let mut state = self.state.lock().unwrap();
        state.expiry.remove(&id);
        state.after_download.remove(&id);
        state.retry.batches.remove(&id);
        state.retry.slots.retain(|(owner, _)| *owner != id);
    }
    pub(super) fn stop(&self) {
        self.state.lock().unwrap().stop = true;
        self.wake.notify_one();
        self.progress.notify_one();
    }
    fn take(&self, now: Instant) -> Changes {
        let mut state = self.state.lock().unwrap();
        let mut changes = std::mem::take(&mut state.ready);
        if state.retry_at.is_some_and(|at| at <= now) {
            state.retry_at = None;
            let retry = std::mem::take(&mut state.retry);
            changes.flush |= retry.flush;
            changes.abandoned |= retry.abandoned;
            changes.rewatch |= retry.rewatch;
            changes.batches.extend(retry.batches);
            changes.slots.extend(retry.slots);
        }
        if state.policy.is_some_and(|at| at <= now) {
            changes.policy = crate::received::setting().days() != 0;
            state.policy = changes.policy.then_some(now + HOUR);
        }
        state.expiry.retain(|id, at| {
            if *at <= now {
                changes.batches.insert(*id);
                false
            } else {
                true
            }
        });
        // ReaderPin queues a batch when the last reader (including the
        // whole-drop download) leaves. Recheck any move seen during handoff.
        for id in &changes.batches {
            if let Some(paths) = state.after_download.remove(id) {
                changes.paths.extend(paths);
            }
        }
        changes
    }
    fn wait(&self, progress: bool) -> bool {
        let mut state = self.state.lock().unwrap();
        let cv = if progress { &self.progress } else { &self.wake };
        while !state.stop {
            let deadline = if progress {
                state.progress
            } else {
                if !state.ready.empty() {
                    return true;
                }
                state
                    .policy
                    .into_iter()
                    .chain(state.retry_at)
                    .chain(state.expiry.values().copied())
                    .min()
            };
            state = if let Some(at) = deadline {
                let now = Instant::now();
                if at <= now {
                    return true;
                }
                cv.wait_timeout(state, at - now).unwrap().0
            } else {
                cv.wait(state).unwrap()
            };
        }
        false
    }
}

pub(crate) fn cleanup_changed() {
    if let Some(service) = CURRENT.lock().unwrap().upgrade() {
        service.queue.configure(Instant::now());
    }
}

impl Service {
    pub(super) fn start_maintenance(self: &Arc<Self>) -> io::Result<()> {
        self.queue.configure(Instant::now());
        // A busy cleanup or durability barrier must not starve CF's 60 s fetch deadline.
        for (name, progress) in [("oink-cloud-retention", false), ("oink-cloud-progress", true)] {
            let weak = Arc::downgrade(self);
            let queue = self.queue.clone();
            std::thread::Builder::new().name(name.into()).spawn(move || {
                while queue.wait(progress) {
                    let Some(service) = weak.upgrade() else { break };
                    if service.stopping.load(Ordering::Acquire) {
                        break;
                    }
                    if progress {
                        service.progress_due(Instant::now());
                    } else {
                        service.run_due(Instant::now());
                    }
                }
            })?;
        }
        Ok(())
    }
    pub(super) fn track_request(&self, id: u64, request: Arc<Request>, now: Instant) {
        let mut requests = self.requests.lock().unwrap();
        requests.insert(id, request);
        if requests.len() == 1 {
            self.queue.state.lock().unwrap().progress = Some(now + PROGRESS);
            self.queue.progress.notify_one();
        }
    }
    pub(super) fn untrack_request(&self, id: u64) {
        let mut requests = self.requests.lock().unwrap();
        requests.remove(&id);
        if requests.is_empty() {
            self.queue.state.lock().unwrap().progress = None;
            self.queue.progress.notify_one();
        }
    }
    pub(super) fn progress_due(&self, now: Instant) {
        let mut state = self.queue.state.lock().unwrap();
        if state.progress.is_some_and(|at| at <= now) {
            state.progress = Some(now + PROGRESS);
            drop(state);
            self.report_progress();
        }
    }
    pub(super) fn run_due(&self, now: Instant) {
        let mut changes = self.queue.take(now);
        if changes.empty() {
            return;
        }
        if changes.rewatch {
            self.watch.stop();
            if self.watch.start(self).is_ok() {
                changes.full = true;
            } else {
                self.queue.retry(|work| work.rewatch = true);
            }
        }
        if changes.abandoned {
            self.cleanup_abandoned();
        }
        self.reconcile(changes, now);
    }
}
