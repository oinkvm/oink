//! The array is oldest first. Touches are memory-only. Choose victims before
//! writing, then forget them only after the atomic replacement succeeds.
use super::*;

#[derive(Default)]
struct Size(u64);
impl io::Write for Size {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Grant {
    fn encoded_size(&self) -> io::Result<u64> {
        if let Some(size) = self.bytes.get() {
            return Ok(*size);
        }
        let mut size = Size::default();
        serde_json::to_writer(&mut size, self).map_err(|_| unavailable(Unavailable::InvalidData))?;
        let _ = self.bytes.set(size.0);
        Ok(size.0)
    }

    // Keep the token, original request, metadata and root order on the live
    // half. Only it has snapshots. The two halves never share node storage.
    pub(super) fn split(mut self) -> (Option<Self>, Option<Self>) {
        if self.snapshots.is_empty() {
            return (Some(self), None);
        }
        if self.snapshots.len() == self.roots.len() {
            return (None, Some(self));
        }
        let temporary: HashSet<_> = self.snapshots.iter().map(|s| s.root).collect();
        let nodes = std::mem::take(&mut self.nodes);
        let batch = std::mem::take(&mut self.batch);
        let mut real = self.clone();
        real.batch = batch;
        real.snapshots.clear();
        real.clipboard = false;
        real.requested.clear();
        real.roots.retain(|root| !temporary.contains(root));
        real.native = self.native.restricted(&real.root_ids());
        for (id, node) in nodes {
            if temporary.contains(&node.root) {
                self.nodes.insert(id, node);
            } else {
                real.nodes.insert(id, node);
            }
        }
        (Some(real), Some(self))
    }

    pub(super) fn root_ids(&self) -> Vec<NodeId> {
        self.roots.iter().copied().map(NodeId).collect()
    }
}

impl State {
    pub(super) fn touch(&mut self, token: LinkToken) {
        let grants = &mut self.journal.grants;
        if grants.last().is_some_and(|g| g.token != token)
            && let Some(index) = grants.iter().position(|g| g.token == token)
        {
            grants[index..].rotate_left(1);
        }
    }
}

impl SourceGrants {
    pub(super) fn persist(&self, state: &mut State, creating: Option<LinkToken>) -> io::Result<()> {
        let grants = &state.journal.grants;
        let empty = br#"{"schema":1,"grants":[]}"#.len() as u64;
        let mut size = empty + grants.len().saturating_sub(1) as u64;
        // Reserve the full budget even for a Hover. A later Drop must not
        // compete for space already promised to its directory view.
        let mut preview_only = false;
        let mut preview_bytes = 0;
        for grant in grants {
            let bytes = grant.encoded_size()?;
            size += bytes;
            if !grant.active {
                preview_bytes += bytes + 1; // including its array separator
                preview_only |= Some(grant.token) == creating;
            }
        }
        let current = state.session.clipboard.as_ref().map(|c| c.offer);
        let mut victims = HashSet::new();
        for grant in grants {
            if size <= self.0.limit {
                break;
            }
            if Some(grant.token) == creating
                || !grant.active
                || (current.is_some() && grant.offered == current)
                || Arc::strong_count(&grant.pin) > 1
            {
                continue;
            }
            size -= grant.encoded_size()? + u64::from(victims.len() + 1 < grants.len());
            victims.insert(grant.token);
        }
        if size > self.0.limit {
            return Err(unavailable(Unavailable::LimitExceeded));
        }
        // Evictions still have to survive a restart, even during a preview.
        if preview_only && victims.is_empty() {
            return Ok(());
        }
        #[derive(Serialize)]
        struct Durable<'a> {
            schema: u8,
            grants: Vec<&'a Grant>,
        }
        let durable = Durable {
            schema: 1,
            grants: grants
                .iter()
                .filter(|g| g.active && !victims.contains(&g.token))
                .collect(),
        };
        // With no durable grants there is no separator before the first preview.
        size = if durable.grants.is_empty() {
            empty
        } else {
            size - preview_bytes
        };
        let mut bytes = Vec::with_capacity(size as usize);
        serde_json::to_writer(&mut bytes, &durable).map_err(|_| unavailable(Unavailable::InvalidData))?;
        if bytes.len() as u64 > self.0.limit {
            return Err(unavailable(Unavailable::LimitExceeded));
        }
        debug_assert_eq!(bytes.len() as u64, size);
        oink_foundation::storage::atomic_write(&self.0.path, &bytes)
            .map_err(|error| io::Error::new(error.kind(), format!("source link journal commit: {error}")))?;
        if !victims.is_empty() {
            state.journal.grants.retain(|g| !victims.contains(&g.token));
        }
        Ok(())
    }

    /// Stage a single changed grant. Nothing about a failed listing, activation
    /// or creation (including its evictions) may become visible to readers.
    pub(super) fn commit(&self, state: &mut State, mut grant: Grant) -> io::Result<()> {
        Journal::validate_grants(std::slice::from_ref(&grant))?;
        let token = grant.token;
        grant.bytes.take();
        let grants = &mut state.journal.grants;
        let old = grants
            .iter()
            .position(|g| g.token == token)
            .map(|i| (i, grants.remove(i)));
        grants.push(grant);
        if let Err(error) = self.persist(state, Some(token)) {
            state.journal.grants.pop();
            if let Some((i, grant)) = old {
                state.journal.grants.insert(i, grant);
            }
            return Err(error);
        }
        Ok(())
    }
}
