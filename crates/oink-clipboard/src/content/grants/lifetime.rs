//! Independent, memory-only receiver lifetimes. A completed file or final
//! directory page counts only once the transport has accepted it.
use super::*;

pub(super) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

impl Session {
    /// A committed transfer ends provisional references to those same bytes.
    /// Other receivers and the current clipboard remain independent owners.
    fn end_fetch(&mut self, matches: impl Fn(&Grant, &Snapshot) -> bool) {
        let mut completed = HashSet::new();
        for grant in self.grants.iter().filter(|g| g.active) {
            for snapshot in &grant.snapshots {
                if matches(grant, snapshot) {
                    completed.insert(snapshot.id);
                }
            }
        }
        if !completed.is_empty() {
            self.retire(|g, s| {
                if g.active {
                    matches(g, s)
                } else {
                    completed.contains(&s.id)
                }
            });
        }
    }

    pub(super) fn retire(&mut self, matches: impl Fn(&Grant, &Snapshot) -> bool) {
        for grant in &mut self.grants {
            let roots: HashSet<_> = grant
                .snapshots
                .iter()
                .filter(|s| matches(grant, s))
                .map(|s| s.root)
                .collect();
            if roots.is_empty() {
                continue;
            }
            grant.partial = true;
            grant.snapshots.retain(|snapshot| {
                if roots.contains(&snapshot.root) {
                    self.removals.push(snapshot.clone());
                    return false;
                }
                true
            });
            let token = grant.token;
            self.progress
                .retain(|(t, root, _, _), _| *t != token || !roots.contains(root));
            grant.nodes.retain(|_, node| {
                if roots.contains(&node.root) {
                    self.sent.remove(&(token, node.entry.id));
                    return false;
                }
                true
            });
            grant.roots.retain(|id| !roots.contains(id));
            if !grant.snapshots.is_empty() {
                grant.native = grant.native.restricted(&grant.root_ids());
            }
        }
        self.grants.retain(|g| !g.snapshots.is_empty());
        // Hash tables otherwise retain the largest folder ever sent.
        if self.progress.capacity() > self.progress.len().saturating_mul(4) {
            self.progress.shrink_to_fit();
        }
        if self.sent.capacity() > self.sent.len().saturating_mul(4) {
            self.sent.shrink_to_fit();
        }
    }
}

// Acquiring native bytes may take a long time. Retire authority immediately
// even then, but defer unlinking until any reuser has published its reference.
// This guard drains deferred deletes on both success and early returns.
pub(super) struct Fulfilment<'a> {
    store: &'a SourceGrants,
    _exclusive: std::sync::MutexGuard<'a, ()>,
}
impl Drop for Fulfilment<'_> {
    fn drop(&mut self) {
        let mut state = self.store.0.state.lock().unwrap();
        state.session.fulfilling = false;
        if let Err(error) = self.store.cleanup(&mut state) {
            tracing::warn!(kind=?error.kind(), "deferred source snapshot removal failed");
        }
    }
}

impl SourceGrants {
    pub(super) fn begin_fulfilment(&self, clipboard: bool) -> Fulfilment<'_> {
        let guard = Fulfilment {
            store: self,
            _exclusive: self.0.fulfilment.lock().unwrap(),
        };
        self.0.state.lock().unwrap().session.fulfilling = true;
        if clipboard {
            self.0.has_clipboard_cache.store(true, Ordering::Release);
        }
        guard
    }

    pub(super) fn cleanup(&self, state: &mut State) -> io::Result<()> {
        let session = &mut state.session;
        self.schedule(session);
        if session.fulfilling {
            return Ok(());
        }
        self.0.has_clipboard_cache.store(
            session.clipboard.as_ref().is_some_and(|c| !c.roots.is_empty()),
            Ordering::Release,
        );
        if session.removals.is_empty() {
            return Ok(());
        }
        // A cancelled reader loses authority immediately. Keep only the
        // snapshot ID and removal candidate until the last handle closes.
        let (waiting, ready): (Vec<_>, Vec<_>) = std::mem::take(&mut session.removals)
            .into_iter()
            .partition(|snapshot| session.readers.contains_key(&snapshot.id));
        session.removals = waiting;
        fulfilled::remove_unreferenced(&self.0.path, &ready, session)
    }

    pub fn sent(&self, peer: DeviceId, token: LinkToken, node: NodeId) -> io::Result<()> {
        let mut state = self.0.state.lock().unwrap();
        let grant = Self::admitted_node(&state, peer, token, node)?;
        if !grant.active {
            return Err(unavailable(Unavailable::Permission));
        }
        if grant.snapshots.is_empty() {
            return Ok(());
        }
        let root = grant.nodes[&node.0].root;
        state.session.sent.insert((token, node));
        let grant = Self::admitted_node(&state, peer, token, node)?;
        let complete = grant.nodes.values().filter(|entry| entry.root == root).all(|entry| {
            (grant.omit_ds_store && file_filter::hidden(&grant.nodes, entry.entry.id.0))
                || entry.entry.kind.symlink_target().is_some()
                || state.session.sent.contains(&(token, entry.entry.id))
        });
        if complete {
            state.session.end_fetch(|g, s| g.token == token && s.root == root);
            self.cleanup(&mut state)?;
        }
        Ok(())
    }
    pub(super) fn now_ms(&self) -> u64 {
        self.0.clock_epoch_ms.saturating_add(
            self.0
                .clock_started
                .elapsed()
                .as_millis()
                .try_into()
                .unwrap_or(u64::MAX),
        )
    }
    pub(super) fn schedule(&self, session: &Session) {
        let next = session
            .grants
            .iter()
            .filter(|g| g.active)
            .flat_map(|g| &g.snapshots)
            .map(|s| s.deadline_ms)
            .min();
        self.0.deadline.send_if_modified(|old| {
            if *old == next {
                return false;
            }
            *old = next;
            true
        });
    }
    /// The clipboard and drag registries share one store. Only the clipboard
    /// actor drives this timer, also while clipboard watching is suspended.
    pub async fn run_expiry(&self) {
        let mut deadlines = self.0.deadline.subscribe();
        loop {
            let deadline = *deadlines.borrow_and_update();
            let Some(deadline) = deadline else {
                if deadlines.changed().await.is_err() {
                    return;
                }
                continue;
            };
            let delay = std::time::Duration::from_millis(deadline.saturating_sub(self.now_ms()));
            tokio::select! {
                _ = deadlines.changed() => continue,
                _ = tokio::time::sleep(delay) => {}
            }
            let store = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let mut state = store.0.state.lock().unwrap();
                if let Err(error) = store.expire_locked(&mut state, store.now_ms()) {
                    tracing::warn!(kind=?error.kind(), "source snapshot expiry failed");
                }
            })
            .await;
        }
    }
    pub(super) fn expire_locked(&self, state: &mut State, now: u64) -> io::Result<()> {
        state.session.end_fetch(|_, s| s.deadline_ms <= now);
        self.cleanup(state)
    }
    pub(super) fn fetch_progress_at(
        &self,
        peer: DeviceId,
        token: LinkToken,
        id: NodeId,
        kind: u8,
        through: u64,
        now: u64,
    ) -> io::Result<()> {
        let mut state = self.0.state.lock().unwrap();
        let grant = Self::admitted_node(&state, peer, token, id)?;
        if !grant.active || grant.snapshots.is_empty() {
            return Ok(());
        }
        let root = grant.nodes[&id.0].root;
        let session = &mut state.session;
        let snapshot = session
            .grants
            .iter_mut()
            .find(|g| g.token == token)
            .unwrap()
            .snapshots
            .iter_mut()
            .find(|s| s.root == root)
            .unwrap();
        if snapshot.deadline_ms <= now {
            return Err(unavailable(Unavailable::NoProgress));
        }
        let key = (token, root, kind, id.0);
        let progress = through > session.progress.get(&key).copied().unwrap_or(0);
        if progress {
            session.progress.insert(key, through);
        }
        // Repeated reads of the same prefix cannot extend the deadline.
        if !snapshot.started || progress {
            snapshot.started = true;
            snapshot.deadline_ms = now.saturating_add(crate::model::NO_PROGRESS_MS);
            self.schedule(session);
        }
        Ok(())
    }
    pub(super) fn fetch_progress(
        &self,
        peer: DeviceId,
        token: LinkToken,
        id: NodeId,
        kind: u8,
        through: u64,
    ) -> io::Result<()> {
        self.fetch_progress_at(peer, token, id, kind, through, self.now_ms())
    }
    /// Leaving a hover host cancels its context, not the source drag.
    pub fn abandon(&self, peer: DeviceId, token: LinkToken) -> io::Result<()> {
        let mut state = self.0.state.lock().unwrap();
        let grant = Self::admitted(&state, peer, token)?;
        if !grant.active || grant.snapshots.is_empty() {
            return Ok(());
        }
        state.session.end_fetch(|g, _| g.token == token);
        self.cleanup(&mut state)
    }
}
