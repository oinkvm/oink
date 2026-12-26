use super::super::{Handle, security, token};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use oink_update::{
    WINDOWS_EPOCH,
    catalog::{self, Check, Expected, Kind, Outcome, Platform, VerifiedCatalog},
    feed::{self, Channel},
    fetch,
    ipc::{Reply, Request},
    trust::Roots,
};
use std::{
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::GetProcessId;
#[derive(Clone)]
struct Registration {
    session: Session,
    seen: Instant,
    quiesced: Option<String>,
}
fn registered_sessions(
    registrations: &BTreeMap<u32, Registration>,
    logged_on: &[u32],
    mut current: impl FnMut(&Session) -> Result<bool, Error>,
) -> Result<Vec<Session>, Error> {
    let mut active = Vec::new();
    for registration in registrations.values() {
        if logged_on.contains(&registration.session.id) && current(&registration.session)? {
            active.push(registration.session.clone());
        }
    }
    Ok(active)
}
const VERIFICATION_BUDGET: Duration = Duration::from_secs(120);
/// Automatic checks: after a successful check, and after a failed one.
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 3600);
const RETRY_INTERVAL: Duration = Duration::from_secs(2 * 3600);

pub(super) struct State {
    status: UpdateStatus,
    policy: MachinePolicy,
    policy_error: Option<Error>,
    queued: Option<Command>,
    local_approval: Option<oink_update::local::Package>,
    registrations: BTreeMap<u32, Registration>,
    transaction: Option<String>,
    shutdown: bool,
    prepared_at: Option<Instant>,
    verification_started: Option<Instant>,
    /// When the next automatic check is due; none until an Oink launch.
    next_check: Option<Instant>,
    /// The current online candidate was discoverable only by request.
    manual_offer: bool,
    /// The queued check is manual: it also offers a skipped build.
    manual_check: bool,
    /// The check the engine is running.
    running_check: Option<Check>,
    /// Bumped only when a new check replaces a queued or running one.
    check_revision: u64,
    revision: u64,
    wake: Option<Arc<super::super::wake::Event>>,
}
fn verification_current(state: &State, revision: u64) -> Result<(), Error> {
    if state.status.error == Some(Error::VerificationTimeout) {
        return Err(Error::VerificationTimeout);
    }
    if state.revision != revision || state.status.phase != Phase::Verifying {
        return Err(Error::Busy);
    }
    Ok(())
}
impl State {
    fn accept_local(&mut self, package: oink_update::local::Package, now: Instant) {
        self.revision = self.revision.wrapping_add(1);
        self.check_revision = self.check_revision.wrapping_add(1);
        self.local_approval = Some(package);
        self.verification_started = Some(now);
        self.queued = None;
        self.manual_check = false;
        self.status.phase = Phase::Verifying;
        self.status.candidate = None;
        self.status.error = None;
    }

    fn expire_verification(&mut self, now: Instant) {
        if self.status.phase == Phase::Verifying
            && self
                .verification_started
                .is_some_and(|start| now.saturating_duration_since(start) >= VERIFICATION_BUDGET)
        {
            self.revision = self.revision.wrapping_add(1);
            self.local_approval = None;
            self.queued = None;
            self.status.phase = Phase::Failed;
            self.status.error = Some(Error::VerificationTimeout);
            // A download that timed out in verification failed for its build.
            self.status.failed_build = self.status.candidate.as_ref().map(|c| c.build);
            tracing::warn!("package verification timed out before session drain");
        }
    }

    /// Checks are asynchronous: callers share a queued or running check and its
    /// result. Only a manual check replaces an automatic one, because it also
    /// offers skipped and manual-check-only builds.
    fn request_check(&mut self, check: Check) {
        if check == Check::Automatic && self.holds_manual_offer() {
            return;
        }
        // A check must not take over the phase or queue of a live transfer.
        if matches!(self.status.phase, Phase::Downloading | Phase::Verifying) {
            return;
        }
        let current = if self.queued == Some(Command::Check) {
            Some(if self.manual_check {
                Check::Manual
            } else {
                Check::Automatic
            })
        } else {
            self.running_check
        };
        if current.is_none_or(|current| current == Check::Automatic && check == Check::Manual) {
            self.restart_check(check);
        }
        self.status.phase = Phase::Checking;
        self.status.error = None;
    }
    /// Queues a check whose result replaces any check queued or running now.
    fn restart_check(&mut self, check: Check) {
        self.check_revision = self.check_revision.wrapping_add(1);
        self.queued = Some(Command::Check);
        self.manual_check = check == Check::Manual;
        self.status.phase = Phase::Checking;
        self.status.error = None;
    }
    /// A backend registers once per launch of Oink, and every launch checks
    /// once. This service outlives the app, so a failure (issue #45: the
    /// network was down) is also retried then instead of at the next timer.
    fn launched(&mut self, now: Instant) {
        if self.policy.policy.preferences.checks_enabled {
            self.next_check = Some(now);
        }
    }
    fn holds_manual_offer(&self) -> bool {
        self.manual_offer && self.status.candidate.as_ref().is_some_and(|c| !c.local_package)
    }
    /// When the next automatic check may start, if one is scheduled.
    fn automatic_due(&self, feed_enabled: bool, pending: bool) -> Option<Instant> {
        // A check would replace a package that is downloading or ready.
        let busy = matches!(
            self.status.phase,
            Phase::Downloading | Phase::Verifying | Phase::Ready | Phase::Quiescing | Phase::Installing
        );
        (feed_enabled
            && !self.holds_manual_offer()
            && self.policy_error.is_none()
            && self.policy.policy.preferences.checks_enabled
            && self.running_check.is_none()
            && self.transaction.is_none()
            && !pending
            && !busy)
            .then_some(self.next_check)
            .flatten()
    }
    /// The next command for the engine, with the kind of check it starts.
    fn next_command(&mut self, now: Instant, feed_enabled: bool) -> Option<(Command, Check)> {
        if self.queued == Some(Command::Check) && self.running_check.is_some() {
            return None;
        }
        if let Some(command) = self.queued.take() {
            let check = if std::mem::take(&mut self.manual_check) {
                Check::Manual
            } else {
                Check::Automatic
            };
            return Some((command, check));
        }
        self.automatic_due(feed_enabled, false)
            .is_some_and(|at| now >= at)
            .then_some((Command::Check, Check::Automatic))
    }
    /// A check finished: the next automatic one is due a day after a success
    /// and two hours after a failure (no source verified).
    fn checked(&mut self, ok: bool, now: Instant) {
        let after = if ok { CHECK_INTERVAL } else { RETRY_INTERVAL };
        self.next_check = Some(now + after);
        self.status.next_check = (self.policy.policy.preferences.checks_enabled && !self.holds_manual_offer())
            .then(|| super::now() + after.as_secs() as i64);
    }
    fn start_check(&mut self, kind: Check) -> FeedQuery {
        self.running_check = Some(kind);
        self.status.phase = Phase::Checking;
        self.status.error = None;
        let channel = self.policy.policy.preferences.channel();
        FeedQuery {
            kind,
            revision: self.check_revision,
            channel,
            seen: self
                .policy
                .watermarks
                .get(&catalog_watermark(channel))
                .cloned()
                .unwrap_or_default(),
        }
    }

    fn finish_check(
        &mut self,
        query: &FeedQuery,
        fetched: Result<FetchedCatalog, Error>,
        now: Instant,
    ) -> Option<Result<Option<Selected>, Error>> {
        self.running_check = None;
        if self.check_revision != query.revision || self.status.phase != Phase::Checking {
            return None;
        }
        let result = fetched.and_then(|fetched| {
            self.apply_catalog(
                fetched.catalog,
                fetched.envelope,
                query.channel,
                fetched.windows_build,
                query.kind,
            )
        });
        self.checked(result.is_ok(), now);
        Some(result)
    }
    fn apply_catalog(
        &mut self,
        catalog: VerifiedCatalog,
        envelope: Vec<u8>,
        channel: Channel,
        windows_build: u32,
        check: Check,
    ) -> Result<Option<Selected>, Error> {
        let plan = catalog.plan(&catalog::Selection {
            installed_build: self.status.current_build,
            successful_build: self.policy.successful_build,
            quarantine: &self.policy.quarantine,
            channel,
            os: os_version(windows_build),
            skipped_build: self.policy.policy.skipped_build,
            check,
        });
        let (plan, error) = match plan {
            Ok(plan) => (Some(plan), None),
            Err(Outcome::UpToDate) => (None, None),
            Err(Outcome::OsUnsupported) => (None, Some(Error::OsUnsupported)),
        };
        let mut candidate = None;
        let mut selected = None;
        let watermark = catalog.watermark().clone();
        if let Some(plan) = plan {
            feed::verify_version(&plan.release.version, &self.status.version)?;
            let release = transaction_release(&plan.release)?;
            candidate = Some(Candidate {
                local_package: false,
                build: release.build,
                version: release.version.clone(),
                size: release.package.length,
                published_at: None,
                severity: if plan.kind == Kind::Critical {
                    feed::Severity::Critical
                } else {
                    feed::Severity::Normal
                },
                notes: Some(release.notes.clone()),
                kind: plan.kind,
                notice: plan.notice,
            });
            selected = Some(Selected {
                catalog: Some(catalog),
                envelope,
                channel,
                kind: plan.kind,
                release,
                prepared: None,
            });
        }
        self.policy.watermarks.insert(catalog_watermark(channel), watermark);
        self.status.checked_at = Some(now());
        self.status.error = error;
        if self.status.failed_build != candidate.as_ref().map(|c| c.build) {
            self.status.failed_build = None;
        }
        self.status.phase = if candidate.is_some() {
            Phase::Available
        } else if error.is_some() {
            Phase::Failed
        } else {
            Phase::Idle
        };
        self.manual_offer = selected
            .as_ref()
            .is_some_and(|s| catalog::manual_check_only(s.release.minimum_updater_schema));
        self.status.candidate = candidate;
        Ok(selected)
    }
    /// Release-page updates cannot be downloaded in the app.
    fn admit_download(&self) -> Result<(), Error> {
        match &self.status.candidate {
            Some(candidate) if candidate.kind != Kind::Manual => Ok(()),
            _ => Err(Error::Policy),
        }
    }
    fn queue_download(&mut self) -> Result<(), Error> {
        self.admit_download()?;
        if matches!(self.status.phase, Phase::Downloading | Phase::Verifying | Phase::Ready) {
            return Ok(());
        }
        self.revision = self.revision.wrapping_add(1);
        self.queued = Some(Command::Download);
        self.status.phase = Phase::Downloading;
        self.status.error = None;
        self.status.progress = Some(0);
        self.status.blockers.clear();
        Ok(())
    }
    fn cancel(&mut self, preparing: bool) -> Result<(), Error> {
        self.revision = self.revision.wrapping_add(1);
        if preparing {
            // Stop draining sessions, but keep the already verified package.
            abort(self)?;
            self.queued = None;
            return Ok(());
        }
        // Publish cancellation here, not on the engine that is blocked in
        // the transfer. Only disposal of its private selection is deferred.
        self.queued = Some(Command::Cancel);
        self.local_approval = None;
        self.verification_started = None;
        self.status.phase = Phase::Idle;
        self.status.candidate = None;
        self.status.error = None;
        self.status.failed_build = None;
        self.status.progress = None;
        self.status.blockers.clear();
        Ok(())
    }
    fn downloading(&self, revision: u64) -> bool {
        self.revision == revision && self.status.phase == Phase::Downloading
    }
    fn download_progress(&mut self, revision: u64, percent: u8) -> bool {
        if !self.downloading(revision) {
            return false;
        }
        self.status.progress = Some(percent);
        true
    }
    fn begin_verification(&mut self, revision: u64) -> Result<u64, Error> {
        if !self.downloading(revision) {
            return Err(Error::Busy);
        }
        self.status.phase = Phase::Verifying;
        self.status.progress = None;
        self.verification_started = Some(Instant::now());
        Ok(self.status.current_build)
    }
    /// A failed download keeps its candidate (and the title-bar button) and
    /// remembers the build the failure belongs to.
    fn download_failed(&mut self, build: u64, error: Error) {
        self.status.phase = Phase::Failed;
        self.status.error = Some(error);
        self.status.progress = None;
        self.status.failed_build = Some(build);
    }
    fn download_ready(&mut self, revision: u64, build: u64) -> Result<(), Error> {
        // A retry can reuse an already prepared, pinned package. Only a
        // fresh transfer needs to pass through Verifying again.
        if !self.downloading(revision) {
            verification_current(self, revision)?;
        }
        self.verification_started = None;
        self.status.phase = Phase::Ready;
        self.status.progress = None;
        if self.status.failed_build == Some(build) {
            self.status.failed_build = None;
        }
        Ok(())
    }
    /// Applies preferences that are already saved. Another channel's catalog
    /// decides what is offered (never an older build), so that checks again.
    fn apply_preferences(&mut self, preferences: Preferences) {
        let old = std::mem::replace(&mut self.policy.policy.preferences, preferences.clone());
        self.status.checks_enabled = preferences.checks_enabled;
        self.status.channel = preferences.channel();
        self.status.update_channel = preferences.update_channel;
        self.status.install_after_download = preferences.install_after_download;
        if preferences.channel() != old.channel() {
            self.revision = self.revision.wrapping_add(1);
            self.status.candidate = None;
            self.status.failed_build = None;
            self.status.progress = None;
            self.verification_started = None;
            self.restart_check(Check::Automatic);
        } else if preferences.checks_enabled && !old.checks_enabled {
            self.request_check(Check::Automatic);
        }
        if !preferences.checks_enabled {
            self.status.next_check = None;
        }
    }
    fn new() -> Result<Self, Error> {
        let policy = policy_store::load(true);
        let receipt = installed()?;
        match policy {
            Ok(policy) => {
                let configured = oink_update::trust::compiled().is_ok();
                Ok(Self::with(initial_status(receipt, &policy, configured), policy))
            }
            Err(error) => {
                tracing::warn!(%error, "machine update policy unavailable at service startup");
                let policy = MachinePolicy::default();
                let mut status = initial_status(receipt, &policy, false);
                status.error = Some(error);
                status.can_change_policy = false;
                let mut state = Self::with(status, policy);
                state.policy_error = Some(error);
                Ok(state)
            }
        }
    }
    fn with(status: UpdateStatus, policy: MachinePolicy) -> Self {
        Self {
            status,
            policy,
            policy_error: None,
            queued: None,
            local_approval: None,
            registrations: BTreeMap::new(),
            transaction: None,
            shutdown: false,
            prepared_at: None,
            verification_started: None,
            next_check: None,
            manual_offer: false,
            manual_check: false,
            running_check: None,
            check_revision: 0,
            revision: 0,
            wake: None,
        }
    }
}
fn initial_status(receipt: msi::Receipt, policy: &MachinePolicy, configured: bool) -> UpdateStatus {
    let preferences = &policy.policy.preferences;
    UpdateStatus {
        current_build: receipt.build,
        version: receipt.version,
        checks_enabled: configured && preferences.checks_enabled,
        channel: preferences.channel(),
        update_channel: preferences.update_channel,
        install_after_download: preferences.install_after_download,
        phase: if configured { Phase::Idle } else { Phase::Disabled },
        candidate: None,
        checked_at: None,
        next_check: None,
        deferred_until: policy.policy.deferred_until,
        blockers: Vec::new(),
        progress: None,
        error: (!configured).then_some(Error::NotConfigured),
        failed_build: None,
        critical_prompted_build: policy.policy.critical_prompted_build,
        scope: Scope::Machine,
        // Every pipe client is the authenticated interactive user of its own
        // session running installed Oink. Oink has one user, who changes the
        // update preferences without elevation.
        can_change_policy: true,
    }
}
fn transaction_phase(journal: &oink_update::transaction::Journal) -> Phase {
    use oink_update::transaction::Stage;
    match journal.stage {
        Stage::Prepared => Phase::Quiescing,
        Stage::AwaitingReboot | Stage::RollbackAwaitingReboot => Phase::AwaitingReboot,
        Stage::Committed => Phase::Committed,
        Stage::RolledBack if journal.rollback_attempted => Phase::RolledBack,
        Stage::RolledBack if journal.failure.is_some() => Phase::Failed,
        Stage::RolledBack => Phase::Idle,
        Stage::RepairRequired => Phase::RepairRequired,
        _ => Phase::Installing,
    }
}
fn journal_status(name: &str) -> Result<(Phase, Option<Error>), Error> {
    let journal = oink_update::transaction::Journal::parse(&protected::read(
        &protected::maintenance().map_err(|_| Error::Storage)?.join(name),
        65536,
    )?)?;
    Ok((transaction_phase(&journal), journal.failure))
}
pub(super) fn dispatch(state: &Arc<Mutex<State>>, id: u32, process: &Handle, request: Request) -> Reply {
    let mut state = state.lock().unwrap();
    state.expire_verification(Instant::now());
    let wake = !matches!(&request, Request::Poll { .. } | Request::Query)
        || (matches!(&request, Request::Poll { .. }) && state.transaction.is_some() && !state.shutdown);
    if pending() {
        let (phase, error) = super::journal()
            .and_then(|journal| {
                let journal = journal.ok_or(Error::Transaction)?;
                Ok((transaction_phase(&journal), journal.failure))
            })
            .unwrap_or((Phase::RepairRequired, Some(Error::RepairRequired)));
        state.status.phase = phase;
        state.status.error = error;
    }
    let result = (|| {
        // SAFETY: process handle is pinned by authenticated pipe dispatch.
        let pid = unsafe { GetProcessId(process.0) };
        let created = protected::created(process.0)?;
        let known = state
            .registrations
            .get(&id)
            .is_some_and(|r| r.session.pid == pid && r.session.created == created);
        match request {
            Request::ApproveLocal { path, sha256 } => {
                if let Some(error) = state.policy_error {
                    return Err(error);
                }
                // Kernel-authenticated process identity + elevated token are the
                // authority. Medium callers cannot manufacture a consent record.
                if !local_admitted(
                    super::pipe::elevated(process),
                    pending(),
                    state.transaction.is_some() || state.local_approval.is_some(),
                    state.status.phase,
                ) {
                    return Err(Error::Policy);
                }
                worker::require_registration()?;
                oink_update::trust::local_packages()?;
                if !oink_update::local::hex(&sha256) {
                    return Err(Error::Signature);
                }
                // Snapshot before replying: the elevated helper's successful
                // reply lets the backend dispose its user-session spool file.
                let (bytes, package) = super::local::read(std::path::Path::new(&path))?;
                if package.sha256 != sha256 {
                    return Err(Error::Signature);
                }
                package.validate(&state.status.version, state.status.current_build, "x64")?;
                let directory = protected::maintenance().map_err(|_| Error::Storage)?.join("downloads");
                protected::directory(&directory).map_err(|_| Error::Storage)?;
                protected::write(&directory.join("candidate.msi"), &bytes)?;
                let build = package.build;
                state.accept_local(package, Instant::now());
                tracing::info!(build, "elevated local package accepted");
            }
            Request::Query => {
                if !pending()
                    && let Some(error) = super::installation_issue()
                {
                    let mut status = state.status.clone();
                    status.phase = Phase::RepairRequired;
                    status.error = Some(error);
                    status.candidate = None;
                    return Ok(Reply::Status {
                        status: Box::new(status),
                    });
                }
            }
            Request::Startup => {
                if pending() && !super::completed() {
                    if !super::input_allowed() {
                        return Err(Error::Busy);
                    }
                    let journal = super::journal()?.ok_or(Error::Transaction)?;
                    return Ok(Reply::HealthCheck {
                        transaction: journal.transaction,
                        build: state.status.current_build,
                    });
                }
            }
            Request::UserQuit => {
                if !known || pending() {
                    return Err(Error::Busy);
                }
                // Quit remains available while policy repair is deferred.
                if state.policy_error.is_none() {
                    state.policy.policy.next_quit = false;
                    save_policy(&state.policy)?;
                }
            }
            Request::Register { build } => {
                if build != state.status.current_build {
                    return Err(Error::Policy);
                }
                let sid =
                    security::sid_bytes(token(process.0).map_err(|_| Error::Policy)?.0).map_err(|_| Error::Policy)?;
                if state.transaction.is_some() && !known {
                    return Err(Error::Busy);
                }
                state.registrations.insert(
                    id,
                    Registration {
                        session: Session {
                            id,
                            pid,
                            created,
                            sid: STANDARD.encode(sid),
                            build,
                        },
                        seen: Instant::now(),
                        quiesced: None,
                    },
                );
                // The same backend registers again after a pipe failure; only a
                // new process is a launch.
                if !known && !pending() {
                    state.launched(Instant::now());
                }
                return Ok(Reply::Registered);
            }
            Request::Poll { transaction } => {
                if !known {
                    return Err(Error::Policy);
                }
                state.registrations.get_mut(&id).unwrap().seen = Instant::now();
                if let Some(tx) = &state.transaction {
                    if state.shutdown {
                        return Ok(Reply::Shutdown {
                            transaction: tx.clone(),
                        });
                    }
                    return Ok(Reply::Prepare {
                        transaction: tx.clone(),
                    });
                }
                if pending() {
                    let journal = super::journal()?.ok_or(Error::Transaction)?;
                    if matches!(journal.stage, oink_update::transaction::Stage::Recovering) {
                        return if state.registrations[&id].quiesced.as_ref() == Some(&journal.transaction) {
                            Ok(Reply::Shutdown {
                                transaction: journal.transaction,
                            })
                        } else {
                            Ok(Reply::Prepare {
                                transaction: journal.transaction,
                            })
                        };
                    }
                    if super::input_allowed() && !super::completed() {
                        return Ok(Reply::HealthCheck {
                            transaction: journal.transaction,
                            build: state.status.current_build,
                        });
                    }
                }
                if let Some(transaction) = transaction {
                    return Ok(Reply::Abort { transaction });
                }
            }
            Request::Quiesced { transaction } => {
                if !known || !transaction_matches(&state, &transaction) {
                    return Err(Error::Policy);
                }
                let registration = state.registrations.get_mut(&id).unwrap();
                registration.quiesced = Some(transaction);
                registration.seen = Instant::now();
                return Ok(Reply::Registered);
            }
            Request::Busy { transaction, blockers } => {
                if !known || state.transaction.as_ref() != Some(&transaction) || blockers.len() > 32 {
                    return Err(Error::Policy);
                }
                state.status.blockers = blockers;
                if state.transaction.as_ref() == Some(&transaction) {
                    abort(&mut state)?;
                    state.status.phase = Phase::Failed;
                    state.status.error = Some(Error::Busy);
                }
            }
            Request::Health {
                transaction,
                build,
                input_ready,
                routing_ready,
            } => {
                if !known || build != state.status.current_build || !input_ready || !routing_ready {
                    return Err(Error::Policy);
                }
                let directory = transaction_dir(&transaction)?;
                let journal = super::journal()?.ok_or(Error::Transaction)?;
                if journal.transaction != transaction {
                    return Err(Error::Policy);
                }
                protected::write(
                    &directory.join(format!("health-{id}.json")),
                    &serde_json::to_vec(&HealthProof {
                        session: state.registrations[&id].session.clone(),
                        observed_unix: now(),
                    })
                    .map_err(|_| Error::Metadata)?,
                )?;
                return Ok(Reply::Registered);
            }
            Request::Command { command } => {
                if matches!(command, Command::Check | Command::Download | Command::Install { .. }) && !pending() {
                    worker::require_registration()?;
                }
                if let Some(error) = state.policy_error {
                    return Err(error);
                }
                if !matches!(command, Command::Cancel) {
                    oink_update::trust::compiled()?;
                }
                let preparing =
                    (state.transaction.is_some() || state.status.phase == Phase::Quiescing) && !state.shutdown;
                if !command_admitted(
                    &command,
                    preparing,
                    preparing || state.transaction.is_some() || pending(),
                ) {
                    return Err(Error::Busy);
                }
                match command {
                    Command::OpenLocal { .. } => return Err(Error::Policy),
                    Command::SetPreferences { preferences } => {
                        // Authenticated interactive callers only (pipe::peer);
                        // no elevation: these are the one user's preferences.
                        if preparing && preferences.channel() != state.policy.policy.preferences.channel() {
                            abort(&mut state)?;
                        }
                        let mut policy = state.policy.clone();
                        policy.policy.preferences = preferences.clone();
                        save_policy(&policy)?;
                        state.apply_preferences(preferences);
                    }
                    Command::Defer { choice } => {
                        if preparing {
                            abort(&mut state)?;
                        }
                        state.revision = state.revision.wrapping_add(1);
                        state.policy.policy.defer(choice, now());
                        save_policy(&state.policy)?;
                        state.status.deferred_until = state.policy.policy.deferred_until;
                    }
                    Command::Skip { expected_build } => {
                        // Critical and manual updates cannot be skipped.
                        if state.status.candidate.as_ref().map(|c| (c.build, c.kind))
                            != Some((expected_build, Kind::Normal))
                        {
                            return Err(Error::Policy);
                        }
                        if preparing {
                            abort(&mut state)?;
                        }
                        state.revision = state.revision.wrapping_add(1);
                        state.policy.policy.skipped_build = Some(expected_build);
                        save_policy(&state.policy)?;
                        state.manual_offer = false;
                    }
                    Command::Prompted { expected_build } => {
                        if state.status.candidate.as_ref().map(|c| c.build) != Some(expected_build) {
                            return Err(Error::Policy);
                        }
                        state.policy.policy.critical_prompted_build = Some(expected_build);
                        save_policy(&state.policy)?;
                        state.status.critical_prompted_build = Some(expected_build);
                    }
                    Command::Install { expected_build } => {
                        if state.status.phase != Phase::Ready
                            || state.status.candidate.as_ref().map(|c| c.build) != Some(expected_build)
                        {
                            return Err(Error::Policy);
                        }
                        // Explicit intent closes admission immediately; every live
                        // backend must still ACK its bounded correctness fence.
                        state.revision = state.revision.wrapping_add(1);
                        state.status.phase = Phase::Quiescing;
                        state.status.blockers.clear();
                        state.status.error = None;
                        state.queued = Some(Command::Install { expected_build });
                    }
                    Command::Check => state.request_check(Check::Manual),
                    Command::Download => state.queue_download()?,
                    Command::Cancel => state.cancel(preparing)?,
                }
            }
        }
        Ok(Reply::Status {
            status: Box::new(state.status.clone()),
        })
    })();
    if wake && let Some(send) = &state.wake {
        send.signal();
    }
    result.unwrap_or_else(|error| Reply::Error { error })
}
fn local_admitted(elevated: bool, pending: bool, active: bool, phase: Phase) -> bool {
    elevated
        && !pending
        && !active
        && !matches!(
            phase,
            Phase::Downloading | Phase::Verifying | Phase::Quiescing | Phase::Installing
        )
}
fn abort(state: &mut State) -> Result<(), Error> {
    if state.shutdown {
        return Err(Error::Transaction);
    }
    if let Some(transaction) = state.transaction.take() {
        protected::write(&transaction_dir(&transaction)?.join("abort.json"), b"{\"schema\":1}")?;
    }
    state.prepared_at = None;
    state.status.phase = Phase::Ready;
    for registration in state.registrations.values_mut() {
        registration.quiesced = None;
    }
    Ok(())
}
fn command_admitted(command: &Command, preparing: bool, active: bool) -> bool {
    !active
        || (preparing
            && matches!(
                command,
                Command::SetPreferences { .. }
                    | Command::Defer { .. }
                    | Command::Skip { .. }
                    | Command::Prompted { .. }
                    | Command::Cancel
            ))
}
pub(super) fn serve() {
    let Some(events) = super::super::broker::events() else {
        return;
    };
    if let Err(error) = protected::system() {
        tracing::error!(%error, "update service disabled: not running as SYSTEM");
        return;
    }
    for directory in [protected::root(), protected::maintenance()] {
        if let Err(error) = directory.and_then(|path| protected::open_one(&path, true)) {
            tracing::error!(%error, "update storage is unsafe; run the latest Oink installer to restore permissions");
            return;
        }
    }
    let mut initial = match State::new() {
        Ok(state) => state,
        Err(error) => {
            tracing::error!(?error, "update service disabled: state unavailable");
            return;
        }
    };
    let wake = events.engine.clone();
    initial.wake = Some(wake.clone());
    let state = Arc::new(Mutex::new(initial));
    let engine_state = state.clone();
    let engine = std::thread::spawn(move || engine(engine_state, wake));
    let mut workers = BTreeMap::<u32, Endpoint>::new();
    let mut retries = BTreeMap::<u32, Instant>::new();
    // Failed endpoints retry every 500 ms; log each distinct error once.
    let mut reported: Option<String> = None;
    let mut report = |id: u32, error: &dyn std::fmt::Display| {
        let text = error.to_string();
        if reported.as_deref() != Some(text.as_str()) {
            tracing::warn!(session = id, error = %text, "update session endpoint failed");
            reported = Some(text);
        }
    };
    while !super::super::broker::STOP.load(Ordering::Acquire) {
        let now = Instant::now();
        let mut unavailable = None;
        for worker in workers.values() {
            worker.changed.signal();
        }
        if let Ok(sessions) = super::pipe::sessions() {
            let logged_off: Vec<_> = workers.keys().filter(|id| !sessions.contains(id)).copied().collect();
            for id in logged_off {
                workers.remove(&id); // Drop cancels and joins the obsolete endpoint.
            }
            retries.retain(|id, _| sessions.contains(id));
            for id in sessions {
                if workers.get(&id).is_some_and(|worker| !worker.finished()) {
                    continue;
                }
                if let Some(mut worker) = workers.remove(&id)
                    && let Err(error) = worker.join()
                {
                    report(id, &error);
                    retries.insert(id, now + Duration::from_millis(500));
                }
                if retries.get(&id).is_some_and(|at| *at > now) {
                    continue;
                }
                match Endpoint::new(id, state.clone(), events.update.clone()) {
                    Ok(worker) => {
                        workers.insert(id, worker);
                        retries.remove(&id);
                    }
                    Err(error) => {
                        report(id, &error);
                        retries.insert(id, Instant::now() + Duration::from_millis(500));
                    }
                }
            }
        } else {
            unavailable = Some(now + Duration::from_millis(500));
        }
        // No session enumeration timer at idle. The old recovery cadence is
        // retained only after an actual endpoint/observation failure.
        let deadline = retries.values().copied().chain(unavailable).min();
        if super::super::wake::wait(&[events.stop.raw(), events.update.raw()], deadline).is_err() {
            break;
        }
    }
    drop(workers);
    let _ = engine.join();
}

struct Endpoint {
    changed: Arc<super::super::wake::Event>,
    cancel: Arc<super::super::wake::Event>,
    task: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    _completion: Option<super::super::wake::Object>,
}
impl Endpoint {
    fn new(id: u32, state: Arc<Mutex<State>>, completed: Arc<super::super::wake::Event>) -> std::io::Result<Self> {
        let changed = super::super::wake::Event::new(false)?;
        let cancel = super::super::wake::Event::new(true)?;
        let (session_changed, cancelled) = (changed.clone(), cancel.clone());
        let task = std::thread::Builder::new()
            .name(format!("oink-update-session-{id}"))
            .spawn(move || super::pipe::serve(id, state, session_changed, cancelled))?;
        let mut endpoint = Self {
            changed,
            cancel,
            task: Some(task),
            _completion: None,
        };
        // A signal from inside the thread can precede is_finished(). Wait for
        // the actual thread object instead, so endpoint recreation cannot stall.
        endpoint._completion = Some(super::super::wake::Object::thread(
            endpoint.task.as_ref().unwrap(),
            completed,
        )?);
        Ok(endpoint)
    }
    fn finished(&self) -> bool {
        self.task.as_ref().is_none_or(|task| task.is_finished())
    }
    fn join(&mut self) -> std::io::Result<()> {
        self.task.take().map_or(Ok(()), |task| {
            task.join()
                .map_err(|_| std::io::Error::other("update endpoint panicked"))?
        })
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        self.cancel.signal();
        let _ = self.join();
    }
}
struct Selected {
    /// None for an elevated local package.
    catalog: Option<VerifiedCatalog>,
    envelope: Vec<u8>,
    channel: Channel,
    kind: Kind,
    release: Release,
    prepared: Option<worker::PreparedPackage>,
}
/// The catalog of `channel` from the first source whose copy fully verifies,
/// with its exact bytes for the install worker to verify again.
fn fetch_catalog(
    trust: &feed::Trust<'_>,
    sources: &[String],
    channel: Channel,
    seen: &feed::Watermark,
    now: i64,
    get: impl FnMut(&str) -> Result<Vec<u8>, Error>,
) -> Result<(VerifiedCatalog, Vec<u8>), Error> {
    let expected = Expected {
        platform: Platform::Windows,
        architecture: ARCH,
        channel,
    };
    fetch::first_verified(
        sources,
        &catalog::path(Platform::Windows, WINDOWS_EPOCH, ARCH, channel),
        get,
        |bytes| Ok((catalog::verify(bytes, trust, &expected, seen, now)?, bytes.to_vec())),
    )
}
#[derive(Clone)]
struct FeedQuery {
    kind: Check,
    revision: u64,
    channel: Channel,
    seen: feed::Watermark,
}
struct FetchedCatalog {
    catalog: VerifiedCatalog,
    envelope: Vec<u8>,
    windows_build: u32,
}
fn check_feed(query: FeedQuery, roots: Roots) -> Result<FetchedCatalog, Error> {
    let sources = oink_update::trust::sources()?;
    let (catalog, envelope) = fetch_catalog(&roots.feed(), &sources, query.channel, &query.seen, now(), |url| {
        fetch::get(url, feed::MAX_FEED as u64, false, &mut |_, _| {})
    })?;
    let windows_build = worker::windows_build()?;
    Ok(FetchedCatalog {
        catalog,
        envelope,
        windows_build,
    })
}
struct FeedCheck {
    query: FeedQuery,
    thread: std::thread::JoinHandle<Result<FetchedCatalog, Error>>,
    _completion: super::super::wake::Object,
}
impl FeedCheck {
    fn new(query: FeedQuery, roots: Roots, wake: Arc<super::super::wake::Event>) -> std::io::Result<Self> {
        // The lifecycle engine must be able to stage a local update even while
        // a catalog response is outstanding. This thread owns only a read-only
        // request snapshot. A superseded response cannot write status or policy.
        let input = query.clone();
        let thread = std::thread::Builder::new()
            .name("oink-update-catalog".into())
            .spawn(move || check_feed(input, roots))?;
        let completion = super::super::wake::Object::thread(&thread, wake)?;
        Ok(Self {
            query,
            thread,
            _completion: completion,
        })
    }
}
fn publish_check(
    state: &Arc<Mutex<State>>,
    selected: &mut Option<Selected>,
    query: &FeedQuery,
    fetched: Result<FetchedCatalog, Error>,
) {
    let mut current = state.lock().unwrap();
    if let Some(result) = current.finish_check(query, fetched, Instant::now()) {
        match result.and_then(|offer| {
            save_policy(&current.policy)?;
            Ok(offer)
        }) {
            Ok(offer) => *selected = offer,
            Err(error) => {
                current.status.phase = Phase::Failed;
                current.status.error = Some(error);
            }
        }
    }
}
fn fetch_download(state: &Mutex<State>, revision: u64, url: &str, length: u64) -> Result<Vec<u8>, Error> {
    if !state.lock().unwrap().downloading(revision) {
        return Err(Error::Busy);
    }
    fetch::get_until(url, length, true, &mut |received, _| {
        // Check every chunk, even when the displayed percentage hasn't changed.
        let percent = (received.min(length) * 100 / length) as u8;
        state.lock().unwrap().download_progress(revision, percent)
    })
}
fn download(
    selected: &Selected,
    roots: &Roots,
    state: &Mutex<State>,
    revision: u64,
) -> Result<worker::PreparedPackage, Error> {
    worker::require_registration()?;
    let catalog = selected.catalog.as_ref().ok_or(Error::Policy)?;
    catalog.ensure_fresh(now())?;
    let package = &selected.release.package;
    let bytes = fetch_download(state, revision, &package.url, package.length)?;
    let installed = state.lock().unwrap().begin_verification(revision)?;
    feed::verify_package(&bytes, package, &roots.feed())?;
    let current = || verification_current(&state.lock().unwrap(), revision);
    current()?;
    let directory = protected::maintenance().map_err(|_| Error::Storage)?.join("downloads");
    protected::directory(&directory).map_err(|_| Error::Storage)?;
    protected::write(&directory.join("candidate.msi"), &bytes)?;
    current()?;
    let previous = catalog
        .catalog()
        .releases
        .iter()
        .find(|r| r.build == installed)
        .map(transaction_release)
        .transpose()?;
    worker::prepare_package(
        selected.release.clone(),
        previous,
        &selected.envelope,
        selected.channel,
        &worker::PackageTrust::Feed(roots.clone()),
        false,
        current,
    )
}
fn engine(state: Arc<Mutex<State>>, wake: Arc<super::super::wake::Event>) {
    let events = super::super::broker::events().unwrap();
    // Arm before reading the durable journal. External installer/worker writes
    // publish by rename; download stream writes do not wake this loop.
    let Ok(mut files) = super::maintenance_notifications() else {
        tracing::error!("update engine cannot subscribe to maintenance storage");
        return;
    };
    // Without compiled release trust the feed is off. Elevated local approvals
    // still need a live engine, package inspection, recovery and health checks.
    let roots = oink_update::trust::compiled();
    tracing::info!(feed_enabled = roots.is_ok(), "Windows local update engine running");
    let mut selected: Option<Selected> = None;
    let mut feed_check: Option<FeedCheck> = None;
    let mut was_pending = pending();
    let mut housekeeping: Option<Cleanup> = None;
    let mut cleanup_retry = None;
    let mut policy_retry = (state.lock().unwrap().policy_error == Some(Error::Metadata)).then(Instant::now);
    let mut worker_process: Option<super::super::wake::Process> = None;
    let mut recovery_attempted = false;
    let mut cleanup_needed = true;
    let mut observed_input = None;
    while !super::super::broker::STOP.load(Ordering::Acquire) {
        state.lock().unwrap().expire_verification(Instant::now());
        let is_pending = pending();
        // Name changes in the maintenance directory wake this loop, including
        // an installer's relaunch request published by rename.
        super::relaunch::consume();
        let input = (is_pending, super::input_allowed());
        if observed_input != Some(input) {
            observed_input = Some(input);
            super::super::broker::changed();
        }
        if is_pending && worker_process.as_ref().is_some_and(|process| process.exited()) {
            tracing::warn!(
                exit_code = worker_process.as_ref().and_then(|process| process.exit_code()),
                "update worker exited with pending state; attempting terminal cleanup"
            );
            worker_process = None;
            // Retry terminal cleanup once, but never respawn a failed recovery
            // worker on its own exit notification.
        }
        let completed = is_pending && worker::finish_committed().unwrap_or(false);
        if is_pending && !completed && !recovery_attempted {
            recovery_attempted = true;
            let watched = (|| {
                let Some(process) =
                    worker::resume_pending().map_err(|_| std::io::Error::other("update worker unavailable"))?
                else {
                    return Ok(());
                };
                let identity = super::super::wake::Process::identity(&process)?;
                if worker_process.as_ref().is_none_or(|old| !old.matches(identity)) {
                    worker_process = Some(super::super::wake::Process::new(process, wake.clone())?);
                }
                Ok::<_, std::io::Error>(())
            })();
            if let Err(error) = watched {
                tracing::warn!(%error, "update recovery could not start; manual repair may be required");
            }
        } else if !is_pending {
            worker_process = None;
            recovery_attempted = false;
        }
        if !is_pending {
            let mut state = state.lock().unwrap();
            let retry_due = policy_retry.is_some_and(|at| Instant::now() >= at);
            let first_attempt = policy_retry.is_none() && matches!(state.policy_error, Some(Error::Busy));
            if was_pending || retry_due || first_attempt {
                policy_retry = None;
                match policy_store::load(true) {
                    Ok(policy) => {
                        state.status.checks_enabled = roots.is_ok() && policy.policy.preferences.checks_enabled;
                        state.status.channel = policy.policy.preferences.channel();
                        state.status.update_channel = policy.policy.preferences.update_channel;
                        state.status.install_after_download = policy.policy.preferences.install_after_download;
                        state.status.deferred_until = policy.policy.deferred_until;
                        state.status.critical_prompted_build = policy.policy.critical_prompted_build;
                        state.status.can_change_policy = true;
                        state.policy = policy;
                        if state.policy_error.take().is_some() && !was_pending {
                            state.status.phase = if roots.is_ok() { Phase::Idle } else { Phase::Disabled };
                            state.status.error = roots.as_ref().err().copied();
                        }
                    }
                    Err(error) => {
                        if error == Error::Busy {
                            // As with maintenance cleanup, the lock owner can
                            // close its exclusive handle without a name-change
                            // notification. Retry on the existing lock cadence.
                            policy_retry = Some(Instant::now() + Duration::from_secs(1));
                        } else {
                            tracing::error!(%error, "machine update policy unavailable after maintenance");
                        }
                        state.policy_error = Some(error);
                        state.status.checks_enabled = false;
                        state.status.can_change_policy = false;
                        if !was_pending {
                            state.status.phase = Phase::Disabled;
                            state.status.error = Some(error);
                        }
                    }
                }
            }
        } else {
            policy_retry = None;
        }
        if was_pending && !is_pending {
            let mut state = state.lock().unwrap();
            state.transaction = None;
            state.shutdown = false;
            let (phase, error) =
                journal_status("last-result.json").unwrap_or((Phase::RepairRequired, Some(Error::RepairRequired)));
            state.status.phase = phase;
            state.status.candidate = None;
            state.status.error = error;
            // Preserve the durable install outcome for the relaunched UI;
            // an automatic check must not immediately replace it with Idle.
            state.next_check = Some(Instant::now() + CHECK_INTERVAL);
            cleanup_needed = true;
            selected = None;
        }
        was_pending = is_pending;
        if feed_check.as_ref().is_some_and(|check| check.thread.is_finished()) {
            let check = feed_check.take().unwrap();
            let result = check.thread.join().unwrap_or(Err(Error::Network));
            publish_check(&state, &mut selected, &check.query, result);
        }
        // Consume consent before scheduling another feed check. Copy untrusted
        // input only after elevation, then bind the exact displayed hash in the
        // protected staging directory before inspecting any installation plan.
        let approval = {
            let mut current = state.lock().unwrap();
            current.local_approval.take().map(|package| (package, current.revision))
        };
        if let Some((package, revision)) = approval {
            let result = (|| {
                let _ = finish_housekeeping(&mut housekeeping);
                let receipt = installed()?;
                package.validate(&receipt.version, receipt.build, "x64")?;
                if package.minimum_windows_build > worker::windows_build()? {
                    return Err(Error::OsUnsupported);
                }
                let release = package.release();
                let local_trust = worker::PackageTrust::Local(oink_update::trust::local_packages()?);
                let prepared = worker::prepare_package(
                    release.clone(),
                    None,
                    &[],
                    Channel::default(),
                    &local_trust,
                    true,
                    || Ok(()),
                )?;
                let mut current = state.lock().unwrap();
                current.expire_verification(Instant::now());
                verification_current(&current, revision)?;
                selected = Some(Selected {
                    catalog: None,
                    envelope: vec![],
                    channel: Channel::default(),
                    kind: Kind::Normal,
                    release,
                    prepared: Some(prepared),
                });
                current.status.candidate = Some(package.candidate());
                current.status.phase = Phase::Ready;
                current.verification_started = None;
                current.queued = Some(Command::Install {
                    expected_build: package.build,
                });
                Ok::<_, Error>(())
            })();
            if let Err(error) = result {
                let mut state = state.lock().unwrap();
                // A timeout/cancel invalidates this preparation. A newer
                // approval must keep its own status when the old I/O returns.
                if state.revision == revision {
                    tracing::warn!(build = package.build, %error, "local package preparation failed");
                    state.status.phase = Phase::Failed;
                    state.status.error = Some(error);
                }
            }
        }
        let command = {
            let mut state = state.lock().unwrap();
            if state.transaction.is_some() || pending() {
                None
            } else {
                state
                    .next_command(Instant::now(), roots.is_ok())
                    .map(|(command, check)| {
                        let query = (command == Command::Check).then(|| state.start_check(check));
                        (command, query, state.revision)
                    })
            }
        };
        // A result only counts while nothing replaced its command: checks by a
        // newer check, everything else by the command revision.
        let gate = command.as_ref().map(|(_, _, revision)| *revision);
        let mut failed_download = None;
        let result = (|| {
            if let Some((command, query, revision)) = command {
                match command {
                    Command::Check => {
                        // A failed check keeps an offered candidate downloadable.
                        if state.lock().unwrap().status.candidate.is_none() && selected.take().is_some() {
                            // An immediate recheck can replace queued Cancel.
                            cleanup_needed = true;
                        }
                        let query = query.unwrap();
                        let task = match &roots {
                            Ok(roots) => FeedCheck::new(query.clone(), roots.clone(), wake.clone()).map_err(|error| {
                                tracing::warn!(%error, "cannot start catalog check");
                                Error::Network
                            }),
                            Err(error) => Err(*error),
                        };
                        match task {
                            Ok(task) => feed_check = Some(task),
                            Err(error) => publish_check(&state, &mut selected, &query, Err(error)),
                        }
                    }
                    Command::Download => {
                        let offered = state.lock().unwrap().status.candidate.as_ref().map(|c| c.build);
                        let candidate = selected
                            .as_mut()
                            .filter(|s| Some(s.release.build) == offered && s.kind != Kind::Manual)
                            .ok_or(Error::Policy)?;
                        let build = candidate.release.build;
                        let prepared = if candidate.prepared.is_none() {
                            failed_download = Some(build);
                            // Join collection before touching a new artifact. Cancellation
                            // can arrive here too, before the first network read.
                            let _ = finish_housekeeping(&mut housekeeping);
                            Some(download(candidate, roots.as_ref().map_err(|e| *e)?, &state, revision)?)
                        } else {
                            None
                        };
                        // Check and publish under one lock. A late result must
                        // never become the package of a new request for this build.
                        let mut current = state.lock().unwrap();
                        current.download_ready(revision, build)?;
                        if let Some(prepared) = prepared {
                            candidate.prepared = Some(prepared);
                        }
                        failed_download = None;
                    }
                    Command::Install { expected_build } => {
                        let candidate = selected.as_ref().ok_or(Error::Policy)?;
                        if candidate.prepared.is_none() || candidate.release.build != expected_build {
                            return Err(Error::Policy);
                        }
                        prepare(&state, candidate, revision)?;
                    }
                    Command::Cancel => {
                        cleanup_needed = true;
                        selected = None;
                    }
                    _ => {}
                }
            }
            handover(&state)
        })();
        if let Err(error) = result {
            let mut state = state.lock().unwrap();
            let current = gate.is_none_or(|revision| state.revision == revision);
            if current {
                if let Some(build) = failed_download {
                    state.download_failed(build, error);
                } else {
                    state.status.error = Some(error);
                    state.status.phase = Phase::Failed;
                }
            }
        }
        if housekeeping.as_ref().is_some_and(|task| task.thread.is_finished()) {
            cleanup_needed = finish_housekeeping(&mut housekeeping) == Some(Err(Error::Busy));
            cleanup_retry = cleanup_needed.then(|| Instant::now() + Duration::from_secs(1));
        }
        if cleanup_needed
            && cleanup_retry.is_none_or(|at| Instant::now() >= at)
            && housekeeping.is_none()
            && !pending()
            && selected.as_ref().is_none_or(|candidate| candidate.prepared.is_none())
        {
            match Cleanup::new(wake.clone()) {
                Ok(task) => housekeeping = Some(task),
                Err(error) => {
                    tracing::warn!(%error, "cannot watch update cleanup completion");
                    cleanup_retry = Some(Instant::now() + Duration::from_secs(1));
                }
            }
        }
        let deadline = {
            let state = state.lock().unwrap();
            engine_deadline(&state, Instant::now(), roots.is_ok(), pending())
        };
        let retry = cleanup_retry.filter(|_| {
            cleanup_needed
                && housekeeping.is_none()
                && !pending()
                && selected.as_ref().is_none_or(|candidate| candidate.prepared.is_none())
        });
        let deadline = deadline.into_iter().chain(retry).chain(policy_retry).min();
        match super::super::wake::wait(&[events.stop.raw(), wake.raw(), files.raw()], deadline) {
            Ok(super::super::wake::Woke::Signal(0)) => break,
            Ok(super::super::wake::Woke::Signal(2)) => {
                if let Err(error) = files.rearm() {
                    tracing::error!(%error, "cannot rearm maintenance notification");
                    break;
                }
            }
            Err(error) => {
                tracing::error!(%error, "update engine wait failed");
                break;
            }
            _ => {}
        }
    }
    let _ = finish_housekeeping(&mut housekeeping);
}
fn engine_deadline(state: &State, now: Instant, feed_enabled: bool, pending: bool) -> Option<Instant> {
    let check = state.automatic_due(feed_enabled, pending).map(|at| at.max(now));
    let verification = (state.status.phase == Phase::Verifying)
        .then_some(state.verification_started.map(|at| at + VERIFICATION_BUDGET))
        .flatten();
    let handover = (state.transaction.is_some() && !state.shutdown)
        .then_some(state.prepared_at.map(|at| at + Duration::from_secs(20)))
        .flatten();
    [check, verification, handover].into_iter().flatten().min()
}
struct Cleanup {
    thread: std::thread::JoinHandle<Result<(), Error>>,
    _completion: super::super::wake::Object,
}
impl Cleanup {
    fn new(event: Arc<super::super::wake::Event>) -> std::io::Result<Self> {
        let thread = std::thread::spawn(worker::cleanup_completed);
        match super::super::wake::Object::thread(&thread, event) {
            Ok(completion) => Ok(Self {
                thread,
                _completion: completion,
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }
}
fn finish_housekeeping(task: &mut Option<Cleanup>) -> Option<Result<(), Error>> {
    let result = task.take()?.thread.join().unwrap_or(Err(Error::Storage));
    if let Err(error) = result
        && error != Error::Busy
    {
        tracing::warn!(%error, "background update cleanup failed");
    }
    Some(result)
}
fn prepare(state: &Arc<Mutex<State>>, selected: &Selected, expected_revision: u64) -> Result<(), Error> {
    if let Some(catalog) = &selected.catalog {
        catalog.ensure_fresh(now())?;
    }
    let sessions = super::pipe::sessions().map_err(|_| Error::Busy)?;
    let (registrations, revision) = {
        let state = state.lock().unwrap();
        if state.transaction.is_some() || pending() || state.revision != expected_revision {
            return Err(Error::Busy);
        }
        // Only sessions with a running registered backend participate. A logged
        // on session with no Oink process does not need a drain ACK or relaunch.
        let registrations = registered_sessions(&state.registrations, &sessions, worker::process_current)?;
        (registrations, state.revision)
    };
    let transaction = worker::stage(selected.prepared.as_ref().ok_or(Error::Policy)?, registrations)?;
    let mut state = state.lock().unwrap();
    if state.revision != revision {
        protected::write(&transaction_dir(&transaction)?.join("abort.json"), b"{\"schema\":1}")?;
        return Err(Error::Busy);
    }
    state.transaction = Some(transaction);
    state.prepared_at = Some(Instant::now());
    state.status.phase = Phase::Quiescing;
    state.status.blockers.clear();
    // Publishing a maintenance transaction changes input admission now; the
    // supervisor no longer discovers it on a fixed polling interval.
    super::super::broker::changed();
    Ok(())
}
fn handover(state: &Arc<Mutex<State>>) -> Result<(), Error> {
    let mut state = state.lock().unwrap();
    let Some(transaction) = state.transaction.clone() else {
        return Ok(());
    };
    if transaction_dir(&transaction)?.join("abort.json").exists() {
        state.transaction = None;
        state.shutdown = false;
        state.prepared_at = None;
        for registration in state.registrations.values_mut() {
            registration.quiesced = None;
        }
        return Ok(());
    }
    if state.shutdown {
        return Ok(());
    }
    if state
        .prepared_at
        .is_none_or(|at| at.elapsed() >= Duration::from_secs(20))
    {
        abort(&mut state)?;
        return Err(Error::Busy);
    }
    let directory = transaction_dir(&transaction)?;
    let sessions = super::pipe::sessions().map_err(|_| Error::Busy)?;
    let plan: Plan = feed::strict_json(&protected::read(&directory.join("plan.json"), feed::MAX_FEED as u64)?)?;
    if plan.sessions.iter().any(|s| !sessions.contains(&s.id)) {
        abort(&mut state)?;
        return Err(Error::Busy);
    }
    if !plan.sessions.iter().all(|session| {
        state.registrations.get(&session.id).is_some_and(|r| {
            r.session.pid == session.pid
                && r.session.created == session.created
                && r.quiesced.as_ref() == Some(&transaction)
                && r.seen.elapsed() <= Duration::from_secs(5)
        })
    }) {
        return Ok(());
    }
    if !directory.join("worker-ready.json").exists() {
        return Ok(());
    }
    protected::write(
        &directory.join("drained.json"),
        &serde_json::to_vec(&plan.sessions).map_err(|_| Error::Metadata)?,
    )?;
    state.shutdown = true;
    state.status.phase = Phase::Installing;
    Ok(())
}

fn transaction_matches(state: &State, tx: &str) -> bool {
    if state.transaction.as_deref() == Some(tx) {
        return true;
    }
    super::journal()
        .ok()
        .flatten()
        .is_some_and(|journal| journal.transaction == tx)
}

#[cfg(test)]
mod tests {
    use super::super::test_catalog as fixture;
    use super::*;
    use serde_json::json;
    const BETA: Channel = Channel::Beta;
    fn receipt() -> msi::Receipt {
        msi::Receipt {
            schema: 1,
            product: "Oink".into(),
            source_tree_sha256: "a".repeat(64),
            version: "0.3.5".into(),
            build: 305001,
            architecture: "x64".into(),
            minimum_os: "10.0.17763".into(),
            minimum_windows_build: 17763,
            updater_included: true,
            collector_included: false,
            protocol_baseline: 1,
            upgrade_code: String::new(),
            components: vec![],
            signature: String::new(),
        }
    }
    fn preferences(checks_enabled: bool, channel: Channel, install_after_download: bool) -> Preferences {
        Preferences {
            checks_enabled,
            update_channel: Some(channel),
            install_after_download,
        }
    }
    fn check_state() -> State {
        let mut policy = MachinePolicy::default();
        policy.policy.preferences = preferences(true, BETA, true);
        State::with(initial_status(receipt(), &policy, true), policy)
    }
    fn local_package() -> oink_update::local::Package {
        oink_update::local::Package {
            product: oink_update::PRODUCT.into(),
            version: "0.3.8".into(),
            build: 308001,
            architecture: "x64".into(),
            source_tree_sha256: "a".repeat(64),
            minimum_windows_build: 17763,
            length: 10,
            sha256: "b".repeat(64),
            notes: None,
        }
    }
    fn offer(state: &mut State, payload: &serde_json::Value, check: Check) -> Option<Selected> {
        let catalog = fixture::verified(payload, BETA).unwrap();
        state
            .apply_catalog(catalog, fixture::envelope(payload), BETA, 26200, check)
            .unwrap()
    }
    #[test]
    fn the_first_source_whose_catalog_verifies_is_used() {
        let public = fixture::public();
        let trust = fixture::trust(&public);
        let sources = ["https://a.example", "https://b.example", "https://c.example"].map(String::from);
        let good = fixture::envelope(&fixture::payload());
        let mut stale = fixture::payload();
        stale["sequence"] = json!(4);
        let stale = fixture::envelope(&stale);
        let fresh = fixture::verified(&fixture::payload(), BETA).unwrap();
        let seen = fresh.watermark().clone();
        let mut asked = vec![];
        let (catalog, bytes) = fetch_catalog(&trust, &sources, BETA, &seen, fixture::NOW, |url| {
            asked.push(url.to_owned());
            match url.split('/').nth(2) {
                Some("a.example") => Err(Error::Network),
                Some("b.example") => Ok(stale.clone()),
                _ => Ok(good.clone()),
            }
        })
        .unwrap();
        assert_eq!(
            asked[0],
            "https://a.example/windows/v2/win-2026-01/x64/beta/manifest.json"
        );
        assert_eq!(asked.len(), 3);
        assert_eq!((catalog.catalog().sequence, bytes), (5, good.clone()));
        // A verification failure is reported in preference to network failures.
        let fetch = |channel, seen: &feed::Watermark, bytes: &Vec<u8>| {
            fetch_catalog(&trust, &sources, channel, seen, fixture::NOW, |url| {
                if url.starts_with("https://b.") {
                    Ok(bytes.clone())
                } else {
                    Err(Error::Network)
                }
            })
            .map(|_| ())
        };
        assert_eq!(fetch(BETA, &seen, &stale), Err(Error::Replay));
        assert_eq!(
            fetch(Channel::Stable, &feed::Watermark::default(), &good),
            Err(Error::Policy)
        );
        assert_eq!(fetch(BETA, &seen, &good), Ok(()));
        let offline = fetch_catalog(&trust, &sources, BETA, &seen, fixture::NOW, |_| Err(Error::Network));
        assert_eq!(offline.map(|_| ()), Err(Error::Network));
    }
    #[test]
    fn manual_offer_survives_launch_timer_and_reenabling_checks() {
        let mut state = check_state();
        let mut p = fixture::payload();
        p["releases"][2]["minimumUpdaterSchema"] = json!(1003);
        assert_eq!(offer(&mut state, &p, Check::Automatic).unwrap().release.build, 306002);
        assert_eq!(offer(&mut state, &p, Check::Manual).unwrap().release.build, 307001);
        let now = Instant::now();
        state.launched(now);
        assert_eq!(state.next_command(now, true), None);
        state.apply_preferences(preferences(false, BETA, true));
        state.apply_preferences(preferences(true, BETA, true));
        assert_eq!(state.next_command(now, true), None);
        assert_eq!(state.status.phase, Phase::Available);
        assert_eq!(state.status.candidate.as_ref().unwrap().build, 307001);
        assert_eq!(state.admit_download(), Ok(()));
        state.apply_preferences(preferences(true, Channel::Stable, true));
        assert_eq!(state.next_command(now, true), Some((Command::Check, Check::Automatic)));
        assert!(state.status.candidate.is_none());
    }
    #[test]
    fn catalog_plans_become_candidates_with_their_kind_and_notice() {
        let mut state = check_state();
        let mut p = fixture::payload();
        p["rules"] = json!([
            {"installed":[305000,305999],"kind":"critical","target":306002,"notice":{"en":"Security fix"}},
            {"installed":[0,2147483647],"kind":"normal","target":"latest"}
        ]);
        let selected = offer(&mut state, &p, Check::Automatic).unwrap();
        assert_eq!(
            (selected.release.build, selected.kind, selected.channel),
            (306002, Kind::Critical, BETA)
        );
        let candidate = state.status.candidate.clone().unwrap();
        assert_eq!(
            (
                candidate.build,
                candidate.kind,
                candidate.severity,
                candidate.local_package
            ),
            (306002, Kind::Critical, feed::Severity::Critical, false)
        );
        assert_eq!(candidate.notice.unwrap().for_language("en"), "Security fix");
        assert_eq!(candidate.notes.unwrap().for_language("zh-Hans"), "修复");
        assert_eq!(state.status.phase, Phase::Available);
        assert!(state.status.checked_at.is_some());
        assert_eq!(state.policy.watermarks[&catalog_watermark(BETA)].sequence, 5);
        assert!(!state.policy.watermarks.contains_key("stable"));
        assert_eq!(state.admit_download(), Ok(()));
        // Manual-only updates are shown with their notes but never downloaded.
        p["rules"] = json!([{"installed":[0,2147483647],"kind":"manual","target":"latest"}]);
        assert_eq!(offer(&mut state, &p, Check::Automatic).unwrap().kind, Kind::Manual);
        let candidate = state.status.candidate.clone().unwrap();
        assert_eq!(
            (candidate.build, candidate.kind, candidate.notice),
            (307001, Kind::Manual, None)
        );
        assert_eq!(state.admit_download(), Err(Error::Policy));
        // A skipped normal update is silent for automatic checks only.
        state.policy.policy.skipped_build = Some(307001);
        assert!(offer(&mut state, &fixture::payload(), Check::Automatic).is_none());
        assert_eq!((state.status.phase, &state.status.candidate), (Phase::Idle, &None));
        assert_eq!(state.admit_download(), Err(Error::Policy));
        assert!(offer(&mut state, &fixture::payload(), Check::Manual).is_some());
        // A release this installation is routed to may need a newer Windows.
        let mut p = fixture::payload();
        for release in p["releases"].as_array_mut().unwrap() {
            release["minimumOs"] = json!("10.0.30000");
        }
        assert!(offer(&mut state, &p, Check::Manual).is_none());
        assert_eq!(
            (state.status.phase, state.status.error, &state.status.candidate),
            (Phase::Failed, Some(Error::OsUnsupported), &None)
        );
    }
    #[test]
    fn cancel_download_withdraws_the_offer_before_the_engine_can_reply() {
        for check in [Check::Automatic, Check::Manual] {
            for auto_install in [false, true] {
                for phase in [Phase::Downloading, Phase::Verifying] {
                    let mut state = check_state();
                    state.apply_preferences(preferences(true, BETA, auto_install));
                    offer(&mut state, &fixture::payload(), check).unwrap();
                    state.queue_download().unwrap();
                    let revision = state.revision;
                    assert!(state.download_progress(revision, 10));
                    if phase == Phase::Verifying {
                        state.begin_verification(revision).unwrap();
                    }
                    state.cancel(false).unwrap();
                    assert_ne!(state.revision, revision);
                    assert_eq!(state.status.phase, Phase::Idle);
                    assert!(state.status.candidate.is_none());
                    assert!(state.status.progress.is_none());
                    assert!(state.status.error.is_none());
                    assert_eq!(state.status.install_after_download, auto_install);
                    assert!(state.verification_started.is_none());
                    assert!(!state.download_progress(revision, 10));
                    assert_eq!(state.begin_verification(revision), Err(Error::Busy));
                    assert_eq!(state.download_ready(revision, 307001), Err(Error::Busy));
                    assert_eq!(state.status.phase, Phase::Idle);
                }
            }
        }
    }
    #[test]
    fn recheck_and_download_the_same_build_before_canceled_work_returns() {
        let mut state = check_state();
        let now = Instant::now();
        offer(&mut state, &fixture::payload(), Check::Automatic).unwrap();
        state.queue_download().unwrap();
        let old = state.revision;
        assert_eq!(state.next_command(now, true).unwrap().0, Command::Download);
        state.cancel(false).unwrap();

        // Recheck can replace queued cleanup before the engine wakes up.
        state.request_check(Check::Manual);
        assert_eq!(state.next_command(now, true), Some((Command::Check, Check::Manual)));
        offer(&mut state, &fixture::payload(), Check::Manual).unwrap();
        state.queue_download().unwrap();
        let new = state.revision;
        assert_ne!(new, old);
        state.request_check(Check::Manual);
        assert_eq!(state.next_command(now, true).unwrap().0, Command::Download);
        assert!(state.download_progress(new, 10));
        assert!(!state.download_progress(old, 90));
        assert_eq!(state.status.progress, Some(10));
        assert_eq!(state.begin_verification(old), Err(Error::Busy));
        state.begin_verification(new).unwrap();
        assert_eq!(state.download_ready(old, 307001), Err(Error::Busy));
        assert_eq!(state.status.phase, Phase::Verifying);
        state.download_ready(new, 307001).unwrap();
        assert_eq!(state.status.phase, Phase::Ready);
        assert!(state.status.error.is_none());
    }
    #[cfg(feature = "test-feed")]
    #[test]
    fn canceled_transfer_closes_loopback_connection_before_the_remaining_body() {
        use std::io::{BufRead, BufReader, Read, Write};
        let mut state = check_state();
        offer(&mut state, &fixture::payload(), Check::Manual).unwrap();
        state.queue_download().unwrap();
        let revision = state.revision;
        let state = Arc::new(Mutex::new(state));
        let service = state.clone();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}/candidate.msi", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = BufReader::new(&stream);
            let mut line = String::new();
            while line != "\r\n" {
                line.clear();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
            }
            // Hold the first progress callback until cancellation. The server
            // never sends the remaining 90% and must see the client disconnect.
            let mut current = service.lock().unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n0123456789")
                .unwrap();
            current.cancel(false).unwrap();
            drop(current);
            match stream.read(&mut [0]) {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                    ) => {}
                other => panic!("client did not abandon the response: {other:?}"),
            }
        });
        assert_eq!(fetch_download(&state, revision, &url, 100), Err(Error::Network));
        server.join().unwrap();
        assert_eq!(state.lock().unwrap().status.phase, Phase::Idle);
    }
    #[test]
    fn cancel_install_preparation_keeps_the_ready_package() {
        let mut state = check_state();
        offer(&mut state, &fixture::payload(), Check::Manual).unwrap();
        state.status.phase = Phase::Quiescing;
        state.queued = Some(Command::Install { expected_build: 307001 });
        state.cancel(true).unwrap();
        assert_eq!(state.status.phase, Phase::Ready);
        assert_eq!(state.status.candidate.as_ref().unwrap().build, 307001);
        assert!(state.queued.is_none());
    }
    #[test]
    fn a_failed_download_stays_attached_to_its_build() {
        let mut state = check_state();
        offer(&mut state, &fixture::payload(), Check::Automatic).unwrap();
        state.download_failed(307001, Error::Network);
        assert_eq!(
            (state.status.phase, state.status.error, state.status.failed_build),
            (Phase::Failed, Some(Error::Network), Some(307001))
        );
        assert_eq!(state.status.candidate.as_ref().map(|c| c.build), Some(307001));
        assert_eq!(state.admit_download(), Ok(()));
        // The same build offered again still carries its failure.
        offer(&mut state, &fixture::payload(), Check::Automatic).unwrap();
        assert_eq!(
            (state.status.phase, state.status.failed_build),
            (Phase::Available, Some(307001))
        );
        state.queue_download().unwrap();
        state.begin_verification(state.revision).unwrap();
        state.download_ready(state.revision, 307001).unwrap();
        assert_eq!((state.status.phase, state.status.failed_build), (Phase::Ready, None));
        state.download_failed(307001, Error::Signature);
        // Another build replaces the failure.
        state.policy.quarantine.insert(307001);
        offer(&mut state, &fixture::payload(), Check::Automatic).unwrap();
        assert_eq!(state.status.candidate.as_ref().map(|c| c.build), Some(306002));
        assert_eq!(state.status.failed_build, None);
        // So does a verification that never finished.
        state.status.phase = Phase::Verifying;
        state.verification_started = Some(Instant::now() - VERIFICATION_BUDGET);
        state.expire_verification(Instant::now());
        assert_eq!(state.status.failed_build, Some(306002));
    }
    #[test]
    fn automatic_checks_run_at_launch_then_daily_or_two_hours_after_a_failure() {
        let now = Instant::now();
        let mut state = check_state();
        // Nothing runs until Oink launches.
        assert_eq!(state.automatic_due(true, false), None);
        assert_eq!(state.next_command(now, true), None);
        state.launched(now);
        assert_eq!(state.automatic_due(true, false), Some(now));
        assert_eq!(state.automatic_due(false, false), None);
        assert_eq!(state.automatic_due(true, true), None);
        assert_eq!(state.next_command(now, true), Some((Command::Check, Check::Automatic)));
        state.checked(true, now);
        assert_eq!(state.next_check, Some(now + CHECK_INTERVAL));
        assert!(state.status.next_check.is_some());
        assert_eq!(
            state.next_command(now + CHECK_INTERVAL - Duration::from_secs(1), true),
            None
        );
        assert_eq!(engine_deadline(&state, now, true, false), Some(now + CHECK_INTERVAL));
        assert!(state.next_command(now + CHECK_INTERVAL, true).is_some());
        state.checked(false, now);
        assert_eq!(engine_deadline(&state, now, true, false), Some(now + RETRY_INTERVAL));
        // Another launch checks again at once.
        state.launched(now);
        assert_eq!(
            engine_deadline(&state, now + Duration::from_secs(5), true, false),
            Some(now + Duration::from_secs(5))
        );
        // A package downloading or ready to install is not replaced.
        for phase in [Phase::Downloading, Phase::Verifying, Phase::Ready, Phase::Quiescing] {
            state.status.phase = phase;
            assert_eq!(state.automatic_due(true, false), None, "{phase:?}");
            assert_eq!(state.next_command(now, true), None);
        }
        // With automatic checks off a launch checks nothing; manual checks run.
        let mut off = check_state();
        off.policy.policy.preferences.checks_enabled = false;
        off.launched(now);
        assert_eq!(off.automatic_due(true, false), None);
        off.request_check(Check::Manual);
        assert_eq!(off.next_command(now, true), Some((Command::Check, Check::Manual)));
        off.checked(true, now);
        assert_eq!(off.status.next_check, None);
        // A disabled feed still runs an explicit local install.
        off.queued = Some(Command::Install { expected_build: 44 });
        assert_eq!(
            off.next_command(now, false),
            Some((Command::Install { expected_build: 44 }, Check::Automatic))
        );
    }
    #[test]
    fn manual_checks_join_automatic_ones_or_replace_them_to_show_a_skipped_build() {
        let now = Instant::now();
        let mut state = check_state();
        state.status.error = Some(Error::Network);
        state.request_check(Check::Automatic);
        assert_eq!((state.status.phase, state.status.error), (Phase::Checking, None));
        let automatic = state.check_revision;
        state.request_check(Check::Automatic);
        assert_eq!(state.check_revision, automatic);
        state.request_check(Check::Manual);
        let manual = state.check_revision;
        assert_ne!(manual, automatic);
        for check in [Check::Automatic, Check::Manual] {
            state.request_check(check);
            assert_eq!(state.check_revision, manual);
        }
        assert_eq!(state.next_command(now, true), Some((Command::Check, Check::Manual)));
        // The engine is running the manual check: later requests share it.
        state.running_check = Some(Check::Manual);
        state.request_check(Check::Manual);
        assert_eq!((state.check_revision, &state.queued), (manual, &None));
        state.running_check = Some(Check::Automatic);
        state.request_check(Check::Automatic);
        assert_eq!((state.check_revision, &state.queued), (manual, &None));
        state.request_check(Check::Manual);
        assert_ne!(state.check_revision, manual);
        assert_eq!(state.queued, Some(Command::Check));
        // Checks never invalidate a download or preparation.
        assert_eq!(state.revision, 0);
    }
    #[test]
    fn approval_keeps_verification_when_an_older_catalog_check_returns() {
        for fetched in [
            Err(Error::Network),
            Ok(FetchedCatalog {
                catalog: fixture::verified(&fixture::payload(), BETA).unwrap(),
                envelope: fixture::envelope(&fixture::payload()),
                windows_build: 26200,
            }),
        ] {
            let mut state = check_state();
            let now = Instant::now();
            let query = state.start_check(Check::Automatic);
            state.accept_local(local_package(), now);

            assert!(state.finish_check(&query, fetched, now).is_none());
            assert_eq!(verification_current(&state, state.revision), Ok(()));
            assert_eq!(state.local_approval.as_ref().unwrap().build, 308001);
            assert!(state.status.error.is_none());
            assert!(state.status.checked_at.is_none());
            assert!(state.policy.watermarks.is_empty());
        }
    }
    #[test]
    fn install_command_can_run_before_a_superseded_catalog_request_finishes() {
        let mut state = check_state();
        let now = Instant::now();
        let _outstanding = state.start_check(Check::Automatic);
        state.request_check(Check::Manual);
        assert_eq!(state.next_command(now, true), None);

        let package = local_package();
        let install = Command::Install {
            expected_build: package.build,
        };
        state.accept_local(package, now);
        state.queued = Some(install.clone());
        assert_eq!(state.next_command(now, true), Some((install, Check::Automatic)));
        assert_eq!(state.running_check, Some(Check::Automatic));
        assert_eq!(state.next_command(now, true), None);
    }
    #[test]
    fn the_user_changes_preferences_and_a_new_channel_checks_again() {
        let mut state = check_state();
        assert!(state.status.can_change_policy);
        offer(&mut state, &fixture::payload(), Check::Automatic).unwrap();
        state.download_failed(307001, Error::Network);
        // The update dialog's checkbox keeps the offer and any download.
        state.apply_preferences(preferences(true, BETA, false));
        assert!(!state.status.install_after_download);
        assert_eq!(state.status.failed_build, Some(307001));
        assert!(state.status.candidate.is_some());
        assert_eq!((state.revision, &state.queued), (0, &None));
        state.apply_preferences(preferences(true, Channel::Stable, false));
        assert_eq!(
            (state.status.channel, state.status.update_channel),
            (Channel::Stable, Some(Channel::Stable))
        );
        assert_eq!((&state.status.candidate, state.status.failed_build), (&None, None));
        assert_eq!(
            (state.status.phase, &state.queued),
            (Phase::Checking, &Some(Command::Check))
        );
        assert_ne!(state.revision, 0);
        // A running check of the old channel no longer counts.
        let revision = state.check_revision;
        state.running_check = Some(Check::Automatic);
        state.queued = None;
        state.apply_preferences(preferences(true, BETA, false));
        assert_ne!(state.check_revision, revision);
        // Back on stable, a beta installation is not downgraded.
        let mut stable = fixture::payload();
        stable["channel"] = json!("stable");
        stable["releases"].as_array_mut().unwrap().pop();
        let catalog = fixture::verified(&stable, Channel::Stable).unwrap();
        state.status.current_build = 307001;
        state.status.version = "0.3.7".into();
        let selected = state
            .apply_catalog(catalog, vec![], Channel::Stable, 26200, Check::Manual)
            .unwrap();
        assert!(selected.is_none());
        assert_eq!(state.status.phase, Phase::Idle);
        // Turning automatic checks on checks once.
        let mut off = check_state();
        off.apply_preferences(preferences(false, BETA, true));
        assert_eq!((off.status.checks_enabled, &off.queued), (false, &None));
        off.apply_preferences(preferences(true, BETA, true));
        assert_eq!((off.status.checks_enabled, &off.queued), (true, &Some(Command::Check)));
    }
    #[test]
    fn stalled_verification_fails_and_late_preparation_cannot_install() {
        let mut state = check_state();
        let start = Instant::now();
        state.status.phase = Phase::Verifying;
        state.verification_started = Some(start);
        let revision = state.revision;
        state.expire_verification(start + VERIFICATION_BUDGET - Duration::from_millis(1));
        assert_eq!(state.status.phase, Phase::Verifying);
        state.expire_verification(start + VERIFICATION_BUDGET);
        assert_eq!(state.status.phase, Phase::Failed);
        assert_eq!(state.status.error, Some(Error::VerificationTimeout));
        assert!(state.queued.is_none());
        assert_eq!(verification_current(&state, revision), Err(Error::VerificationTimeout));
    }
    #[test]
    fn cancellation_invalidates_a_prepared_local_package() {
        let mut state = check_state();
        state.status.phase = Phase::Verifying;
        let revision = state.revision;
        state.revision += 1;
        assert_eq!(verification_current(&state, revision), Err(Error::Busy));
    }
    #[test]
    fn idle_engine_has_no_poll_but_real_business_deadlines_remain() {
        let now = Instant::now();
        let mut state = check_state();
        assert_eq!(engine_deadline(&state, now, true, false), None);
        state.next_check = Some(now + CHECK_INTERVAL);
        assert_eq!(engine_deadline(&state, now, false, false), None);
        state.transaction = Some("private-test".into());
        state.prepared_at = Some(now);
        assert_eq!(
            engine_deadline(&state, now, true, true),
            Some(now + Duration::from_secs(20))
        );
        state.shutdown = true;
        assert_eq!(engine_deadline(&state, now, true, true), None);
        state.transaction = None;
        state.status.phase = Phase::Verifying;
        state.verification_started = Some(now);
        assert_eq!(
            engine_deadline(&state, now, true, false),
            Some(now + VERIFICATION_BUDGET)
        );
    }
    #[test]
    fn local_package_admission_requires_elevation_and_no_live_transaction() {
        for phase in [
            Phase::Idle,
            Phase::Ready,
            Phase::Downloading,
            Phase::Verifying,
            Phase::Quiescing,
            Phase::Installing,
        ] {
            assert!(!local_admitted(false, false, false, phase));
            assert!(!local_admitted(true, true, false, phase));
            assert!(!local_admitted(true, false, true, phase));
        }
        assert!(local_admitted(true, false, false, Phase::Idle));
        assert!(!local_admitted(true, false, false, Phase::Downloading));
        assert!(!local_admitted(true, false, false, Phase::Verifying));
        assert!(!local_admitted(true, false, false, Phase::Quiescing));
        assert!(!local_admitted(true, false, false, Phase::Installing));
    }
    #[test]
    fn sessions_without_oink_and_exited_registrations_do_not_block_install() {
        let registrations = [2, 3, 4]
            .into_iter()
            .map(|id| {
                (
                    id,
                    Registration {
                        session: Session {
                            id,
                            pid: id * 10,
                            created: 1,
                            sid: "test".into(),
                            build: 1,
                        },
                        seen: Instant::now() - Duration::from_secs(30),
                        quiesced: None,
                    },
                )
            })
            .collect();
        let mut queried = Vec::new();
        let selected = registered_sessions(&registrations, &[1, 2, 3], |session| {
            queried.push(session.id);
            Ok(session.id == 2)
        })
        .unwrap();
        assert_eq!(selected.iter().map(|s| s.id).collect::<Vec<_>>(), [2]);
        assert_eq!(queried, [2, 3]);
    }
    #[test]
    fn a_failed_attempt_keeps_a_durable_clear_result() {
        let mut journal = oink_update::transaction::Journal::new("a".repeat(32), 1, 2, "b".repeat(64)).unwrap();
        journal.stage = oink_update::transaction::Stage::RolledBack;
        journal.failure = Some(Error::Busy);
        assert_eq!(transaction_phase(&journal), Phase::Failed);
        journal.rollback_attempted = true;
        assert_eq!(transaction_phase(&journal), Phase::RolledBack);
        assert_eq!(journal.failure, Some(Error::Busy));
    }
    #[test]
    fn policy_changes_cancel_prepare_but_cannot_interrupt_handover() {
        for command in [
            Command::Cancel,
            Command::SetPreferences {
                preferences: Preferences::default(),
            },
            Command::Defer {
                choice: DeferChoice::Hour,
            },
            Command::Skip { expected_build: 2 },
            Command::Prompted { expected_build: 2 },
        ] {
            assert!(command_admitted(&command, true, true));
            assert!(!command_admitted(&command, false, true));
        }
        assert!(!command_admitted(&Command::Install { expected_build: 2 }, true, true));
        assert!(command_admitted(&Command::Check, false, false));
    }
}

#[cfg(all(test, feature = "test-feed"))]
#[test]
fn loopback_fetch_verifies_the_signed_map_and_selects_ui_language() {
    use std::io::{Read, Write};
    let body = include_bytes!("notes-loopback-test.json");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut request = [0u8; 4096];
        let received = stream.read(&mut request).unwrap();
        assert!(received > 0);
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
    });
    let bytes = fetch::get(
        &format!("http://{address}/windows/v1/win-2026-01/stable/manifest.json"),
        feed::MAX_FEED as u64,
        false,
        &mut |_, _| {},
    )
    .unwrap();
    server.join().unwrap();
    let key = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=",
    )
    .unwrap();
    let key: [u8; 32] = key.try_into().unwrap();
    let manifest = feed::verify_manifest(
        &bytes,
        &feed::Trust {
            epoch: oink_update::WINDOWS_EPOCH,
            key: &key,
        },
        &feed::Watermark::default(),
        feed::timestamp("2026-10-20T00:00:00Z").unwrap(),
    )
    .unwrap();
    let quarantine = Default::default();
    let release = manifest
        .select(&feed::Selection {
            windows_build: 22000,
            architecture: "x64",
            installed_build: 32,
            successful_build: 32,
            quarantine: &quarantine,
        })
        .unwrap()
        .unwrap();
    for (language, expected) in [
        ("ja-JP", "テスト日本語"),
        ("ko-KR", "테스트 한국어"),
        ("es-MX", "Prueba"),
        ("de-DE", "TEST English"),
    ] {
        assert_eq!(release.notes.for_language(language), expected);
        eprintln!("loopback Check {language}: {expected}");
    }
}
