//! A current clipboard offer owns immutable bytes independently of receivers.
//! This is session state: sender restart discards every fulfilment.
use super::*;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CurrentClipboard {
    pub offer: oink_foundation::content::OfferId,
    pub key: Option<[u8; 32]>,
    pub roots: Vec<RetainedRoot>,
    #[serde(default, skip_serializing_if = "NativeFileMetadata::is_empty")]
    pub native: NativeFileMetadata,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RetainedRoot {
    pub snapshot: Snapshot,
    pub nodes: BTreeMap<u64, Node>,
}
impl CurrentClipboard {
    pub fn validate(&self) -> io::Result<()> {
        let invalid = || unavailable(Unavailable::InvalidData);
        let mut roots = HashSet::new();
        let mut ids = HashSet::new();
        for root in &self.roots {
            let snapshot = &root.snapshot;
            if snapshot.retired
                || snapshot.started
                || snapshot.deadline_ms != 0
                || snapshot.id == [0; 16]
                || !roots.insert(snapshot.root)
                || root.nodes.is_empty()
            {
                return Err(invalid());
            }
            for (id, node) in &root.nodes {
                if node.root != snapshot.root
                    || node.entry.id.0 != *id
                    || !node.entry.valid()
                    || !ids.insert(*id)
                    || ids.len() > crate::model::MAX_DISCOVERED_NODES
                {
                    return Err(invalid());
                }
                let mut ancestor = *id;
                for depth in 0..256 {
                    let current = root.nodes.get(&ancestor).ok_or_else(invalid)?;
                    match current.entry.parent {
                        Some(parent) if depth < 255 => ancestor = parent.0,
                        None if ancestor == snapshot.root => break,
                        _ => return Err(invalid()),
                    }
                }
                if node.location.fingerprint.directory {
                    let view = node.view.as_ref().ok_or_else(invalid)?;
                    if node.entry.kind != crate::model::NodeKind::Directory
                        || view
                            .entries
                            .iter()
                            .any(|entry| entry.parent != Some(node.entry.id) || !root.nodes.contains_key(&entry.id.0))
                    {
                        return Err(invalid());
                    }
                } else if node.entry.kind != crate::model::NodeKind::File
                    || node.entry.size != crate::model::ContentSize::Known(node.location.fingerprint.size)
                {
                    return Err(invalid());
                }
            }
        }
        self.native.validate(
            &self
                .roots
                .iter()
                .map(|root| NodeId(root.snapshot.root))
                .collect::<Vec<_>>(),
        )?;
        Ok(())
    }
    pub fn retain<'a>(
        &mut self,
        snapshots: impl IntoIterator<Item = &'a Snapshot>,
        all_nodes: &BTreeMap<u64, Node>,
        native: &NativeFileMetadata,
    ) -> io::Result<()> {
        for snapshot in snapshots {
            if self.roots.iter().any(|root| root.snapshot.root == snapshot.root) {
                continue;
            }
            let mut snapshot = snapshot.clone();
            snapshot.retired = false;
            snapshot.started = false;
            snapshot.deadline_ms = 0;
            let nodes = all_nodes
                .iter()
                .filter(|(_, node)| node.root == snapshot.root)
                .map(|(id, node)| (*id, node.clone()))
                .collect();
            self.roots.push(RetainedRoot { snapshot, nodes });
        }
        self.native.extend(
            &native.restricted(
                &self
                    .roots
                    .iter()
                    .map(|root| NodeId(root.snapshot.root))
                    .collect::<Vec<_>>(),
            ),
        )
    }
}
impl SourceGrants {
    /// Notifications arriving during delayed rendering wait on the blocking
    /// worker for its final native key. A skipped notification may be the last.
    pub fn has_clipboard_cache(&self) -> bool {
        self.0.has_clipboard_cache.load(Ordering::Acquire)
    }
    pub fn check_clipboard(&self, probe: impl FnOnce() -> io::Result<[u8; 32]>) -> io::Result<()> {
        self.check_clipboard_with(|_| probe().map(|key| (key, false)))
    }
    pub(in crate::content) fn check_clipboard_with(
        &self,
        probe: impl FnOnce(oink_foundation::content::OfferId) -> io::Result<([u8; 32], bool)>,
    ) -> io::Result<()> {
        if !self.has_clipboard_cache() {
            return Ok(());
        }
        let _exclusive = self.0.fulfilment.lock().unwrap();
        let Some(observed) = self
            .0
            .state
            .lock()
            .unwrap()
            .session
            .clipboard
            .as_ref()
            .filter(|c| !c.roots.is_empty())
            .map(|c| (c.offer, c.key))
        else {
            return Ok(());
        };
        let (key, same_live_source) = probe(observed.0)?;
        let mut state = self.0.state.lock().unwrap();
        if let Some(current) = &mut state.session.clipboard
            && (current.offer, current.key) == observed
            && current.key != Some(key)
        {
            if same_live_source {
                current.key = Some(key);
            } else {
                self.replace_clipboard(&mut state, None)?;
            }
        }
        Ok(())
    }

    /// A pause also relinquishes ownership: no later notification is guaranteed
    /// while watching is off. Never change an independent Drop or real grant.
    pub fn observe_clipboard(&self, current: Option<ClipboardObservation>) -> io::Result<()> {
        let mut state = self.0.state.lock().unwrap();
        if !state.healthy && current.is_some() {
            return Err(unavailable(Unavailable::Permission));
        }
        self.replace_clipboard(&mut state, current)
    }
    fn replace_clipboard(&self, state: &mut State, current: Option<ClipboardObservation>) -> io::Result<()> {
        let session = &mut state.session;
        if let (Some(old), Some((offer, key))) = (&mut session.clipboard, current)
            && (old.offer == offer || (key.is_some() && key == old.key))
        {
            old.offer = offer;
            old.key = key;
            return Ok(());
        }
        let previous = session.clipboard.take();
        session.clipboard = current.map(|(offer, key)| CurrentClipboard {
            offer,
            key,
            roots: Vec::new(),
            native: Default::default(),
        });
        if let Some(previous) = previous
            && !previous.roots.is_empty()
        {
            session
                .removals
                .extend(previous.roots.into_iter().map(|root| root.snapshot));
            session.retire(|g, _| g.clipboard);
            self.cleanup(state)?;
        }
        Ok(())
    }
}
