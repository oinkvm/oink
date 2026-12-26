use super::*;
use crate::content::Provider;
fn node(id: u64, parent: Option<u64>, name: &str, kind: NodeKind) -> FileNode {
    FileNode {
        id: NodeId(id),
        parent: parent.map(NodeId),
        name: name.into(),
        kind,
        size: ContentSize::Known(0),
        version: 1,
        modified_ms: None,
        exec_bits: None,
    }
}
#[test]
fn arrival_commits_directory_and_empty_children_without_native_or_source_reads() {
    let entries = vec![
        node(1, None, "tree", NodeKind::Directory),
        node(2, Some(1), "empty", NodeKind::Directory),
        node(3, Some(1), "zero", NodeKind::File),
    ];
    let real = node(4, None, "linked", NodeKind::File);
    let root = FulfilledRoot {
        node: NodeId(1),
        id: [9; 16],
    };
    let descriptor = Descriptor {
        offer: crate::content::tests::fixture().inventory().id,
        token: super::super::super::grants::LinkToken([1; 32]),
        provisional: false,
        roots: vec![entries[0].clone(), real.clone()],
        fulfilled: vec![root.clone()],
        native: Default::default(),
    };
    let mut link = Some(descriptor.clone());
    let mut local = FinalLocal::default();
    local.commit(&mut link, &root, &entries).unwrap();
    assert_eq!(link.as_ref().unwrap().roots, [real]);
    let bytes = serde_json::to_vec(&(local, link)).unwrap();
    let mut indexed = FinalLocal::default();
    let mut source = Some(descriptor);
    let selected = Manifest::new(&entries).subtree(root.node).unwrap();
    indexed.commit_with(&mut source, &root, || Ok(selected)).unwrap();
    assert_eq!(serde_json::to_vec(&(indexed, source)).unwrap(), bytes);
    assert!(!String::from_utf8_lossy(&bytes).contains("pending"));
    let (local, link): (FinalLocal, Option<Descriptor>) = serde_json::from_slice(&bytes).unwrap();
    let namespace = local.restore(link, &Connector::default()).unwrap();
    assert_eq!(namespace.list(NodeId(1), None).unwrap().entries.len(), 2);
    assert!(namespace.list(NodeId(2), None).unwrap().entries.is_empty());
    assert!(
        namespace.open(NodeId(3), 1, 0).is_err(),
        "FinalLocal never reopens the sender"
    );
    assert_eq!(
        namespace.select(NodeId(4)).unwrap_err().kind(),
        io::ErrorKind::NotConnected
    );
}

// Preserve the former scan as an independent oracle for order, duplicate
// handling, root detachment, cycle rejection and the depth boundary.
#[test]
fn indexed_subtrees_match_the_scan_byte_for_byte() {
    fn scan(root: NodeId, nodes: &[FileNode]) -> io::Result<Vec<FileNode>> {
        let mut pending = vec![(root, 0)];
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        while let Some((id, depth)) = pending.pop() {
            if depth >= 256 || !seen.insert(id) {
                return Err(unavailable(Unavailable::InvalidData));
            }
            let mut entry = nodes
                .iter()
                .find(|e| e.id == id)
                .cloned()
                .ok_or_else(|| unavailable(Unavailable::InvalidData))?;
            pending.extend(nodes.iter().filter(|e| e.parent == Some(id)).map(|e| (e.id, depth + 1)));
            if id == root {
                entry.parent = None;
            }
            entries.push(entry);
        }
        Ok(entries)
    }
    let compare = |nodes: &[FileNode], root| {
        let encode = |result: io::Result<Vec<FileNode>>| {
            result
                .map(|entries| serde_json::to_vec(&entries).unwrap())
                .map_err(|e| reason(&e))
        };
        assert_eq!(encode(scan(root, nodes)), encode(subtree(root, nodes)));
    };
    for n in [1_000, 2_000] {
        let mut tree = vec![node(1, None, "tree", NodeKind::Directory)];
        tree.extend((2..=n + 1).map(|id| node(id, Some(1), &id.to_string(), NodeKind::File)));
        compare(&tree, NodeId(1));
    }
    let mut tree: Vec<_> = (1..=257)
        .map(|id| node(id, (id > 1).then_some(id - 1), "dir", NodeKind::Directory))
        .collect();
    for root in [1, 2, 258] {
        compare(&tree, NodeId(root));
    }
    tree[0].parent = Some(NodeId(3));
    compare(&tree, NodeId(1));
    tree.push(node(257, Some(256), "duplicate", NodeKind::File));
    compare(&tree, NodeId(256));
    compare(&tree, NodeId(257));
}
