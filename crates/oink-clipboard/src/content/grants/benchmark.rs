//! Isolated, opt-in measurement. Stream the fixture so setup does not allocate
//! a second journal. Use --release for timings comparable to a shipped build.
use super::*;

#[test]
#[ignore = "writes a full 64 MiB source journal in a temporary directory"]
fn measure_64_mib_source_journal() {
    use std::{io::Write, time::Instant};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("source");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("sample"), b"sample").unwrap();
    let peer = DeviceId([1; 32]);
    let members = [(peer, [1; 32])];
    let directory = temp.path().join("grants");
    let store = SourceGrants::load(&directory, members).unwrap();
    let source = namespace::Local::new(vec![(NodeId(1), path)]).unwrap();
    let token = store.issue(peer, source.as_ref(), &[NodeId(1)]).unwrap();
    store.open(peer, token).unwrap().list(NodeId(1), None).unwrap();
    let mut grant = store.0.state.lock().unwrap().journal.grants.pop().unwrap();
    let node = grant.nodes[&2].clone();
    for id in 3..=501 {
        let mut child = node.clone();
        child.entry.id = NodeId(id);
        child.entry.name = format!("sample-{id}");
        grant
            .nodes
            .get_mut(&1)
            .unwrap()
            .view
            .as_mut()
            .unwrap()
            .entries
            .push(child.entry.clone());
        grant.nodes.insert(id, child);
    }
    grant.next = 502;
    let mut out = io::BufWriter::new(File::create(&store.0.path).unwrap());
    let prefix = br#"{"schema":1,"grants":["#;
    out.write_all(prefix).unwrap();
    let mut size = prefix.len() as u64 + 2;
    for seq in 1u64.. {
        grant.token.0[..8].copy_from_slice(&seq.to_le_bytes());
        let bytes = serde_json::to_vec(&grant).unwrap();
        let extra = bytes.len() as u64 + u64::from(seq > 1);
        if size + extra > JOURNAL_BYTES {
            break;
        }
        if seq > 1 {
            out.write_all(b",").unwrap();
        }
        out.write_all(&bytes).unwrap();
        size += extra;
    }
    out.write_all(b"]}").unwrap();
    out.write_all(&vec![b' '; (JOURNAL_BYTES - size) as usize]).unwrap();
    out.flush().unwrap();
    out.get_ref().sync_all().unwrap();
    drop((out, grant, store));
    let start = Instant::now();
    let store = SourceGrants::load(&directory, members).unwrap();
    let elapsed = start.elapsed();
    eprintln!("read and validate {} bytes in {elapsed:?}", JOURNAL_BYTES);
    peak_memory();
    let mut state = store.0.state.lock().unwrap();
    let start = Instant::now();
    let first = state.journal.grants[0].clone();
    store.commit(&mut state, first).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(fs::metadata(&store.0.path).unwrap().len(), size);
    eprintln!("rewrite and sync {size} bytes in {elapsed:?}");
    peak_memory();
}

fn peak_memory() {
    #[cfg(target_os = "macos")]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage writes a complete record on success.
        let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
        assert_eq!(status, 0);
        // SAFETY: the call above succeeded. Darwin reports ru_maxrss in bytes.
        let bytes = unsafe { usage.assume_init() }.ru_maxrss;
        eprintln!("process peak RSS {bytes} bytes");
    }
}
