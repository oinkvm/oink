//! User backend only, under the existing instance lock and before any owner
//! opens a store. SYSTEM pre-login copies must never take this path.
use oink_foundation::storage::{atomic_write, preserve_invalid};
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

const RECORDS: &[&str] = &[
    crate::config_module::group_store::STATE_FILE,
    oink_network::pair_journal::FILE,
    "addresses.json",
    "metadata-cache.cbor",
    "detached-screens.json",
    "presence.cbor",
    "layout-visibility-seeded",
    "clipboard-clock.json",
];
const DIRECTORIES: &[&str] = &[
    "source-file-links",
    "layout-profile-joins",
    "layout-profiles",
    "layout-profiles-v2",
];

// A raw Ed25519 seed has no text encoding or checksum. Every 32-byte
// sequence is valid. Never infer corruption from an I/O error or from a
// disagreement with a possibly stale group envelope.
pub(crate) fn prepare(root: &Path) -> io::Result<()> {
    inspect(root, |path| {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Require read + delete access before touching dependent stores.
            // A reader that denies rename must also block recovery.
            options.access_mode(0x8000_0000 | 0x0001_0000).share_mode(1); // GENERIC_READ | DELETE, FILE_SHARE_READ
        }
        let file = options.open(path)?;
        let size = file.metadata()?.len();
        let count = io::copy(&mut file.take(size.saturating_add(1)), &mut io::sink())?;
        if count != size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(count)
    })
}

fn inspect(root: &Path, read: impl FnOnce(&Path) -> io::Result<u64>) -> io::Result<()> {
    let key = root.join("device.key");
    let metadata = match fs::symlink_metadata(&key) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    if !metadata.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if metadata.len() == 32 {
        return Ok(());
    }
    let size = read(&key)?;
    if size != metadata.len() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let reason = "device.key has an invalid length";
    // Retire the key last. An interrupted archival cannot result in a new
    // identity paired with a previous owner's grants or pairing journal.
    for name in RECORDS {
        let path = root.join(name);
        if path.try_exists()? {
            preserve_invalid(&path, &reason)?;
        }
    }
    for name in DIRECTORIES {
        let path = root.join(name);
        if path.try_exists()? {
            if !fs::symlink_metadata(&path)?.is_dir() {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            fs::rename(path, root.join(format!("{name}.invalid-{timestamp}")))?;
        }
    }
    // If the backend exits between retirement and generation, the usual
    // first-run path completes generation on the next launch.
    let marker = root.join(NOTICE);
    atomic_write(&marker, b"1")?;
    preserve_invalid(&key, &reason).inspect_err(|_| {
        let _ = fs::remove_file(marker);
    })
}

const NOTICE: &str = "identity-rebuilt.notice";

/// Only the main UI acknowledges the notice, after a normal user backend
/// has started. Headless launches and restarts leave an unseen notice intact.
pub fn notice(root: &Path, dismiss: bool) -> io::Result<bool> {
    let path = root.join(NOTICE);
    if !dismiss {
        return path.try_exists();
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_errors_never_authorize_a_reset_even_if_reported_as_invalid_data() {
        for error in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::WouldBlock,
            io::ErrorKind::InvalidData,
            io::ErrorKind::Other,
        ] {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("device.key"), b"short").unwrap();
            assert!(inspect(dir.path(), |_| Err(error.into())).is_err());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            assert_eq!(fs::read(dir.path().join("device.key")).unwrap(), b"short");
        }
    }
    #[cfg(windows)]
    #[test]
    fn a_reader_denying_rename_blocks_recovery_before_any_group_change() {
        use std::os::windows::fs::OpenOptionsExt;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("device.key");
        fs::write(&path, b"cut").unwrap();
        let group = home.path().join("group-state.json");
        fs::write(&group, b"group").unwrap();
        let _reader = fs::OpenOptions::new().read(true).share_mode(1).open(&path).unwrap();
        assert!(prepare(home.path()).is_err());
        assert_eq!(fs::read(path).unwrap(), b"cut");
        assert_eq!(fs::read(group).unwrap(), b"group");
        assert!(!notice(home.path(), false).unwrap());
    }

    #[test]
    fn only_bound_state_is_retired_and_notice_is_consumed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in RECORDS.iter().copied().chain(["settings.json", "pairing-blocks.cbor"]) {
            fs::write(root.join(name), b"before").unwrap();
        }
        for name in DIRECTORIES {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("saved"), b"before").unwrap();
        }
        prepare(root).unwrap(); // ordinary missing key, even with old group
        assert!(root.join("group-state.json").exists());
        assert!(!notice(root, false).unwrap());
        fs::write(root.join("device.key"), [0xff; 32]).unwrap();
        prepare(root).unwrap();
        assert!(root.join("group-state.json").exists());
        fs::write(root.join("device.key"), b"broken").unwrap();
        prepare(root).unwrap();
        for name in RECORDS.iter().chain(DIRECTORIES) {
            assert!(!root.join(name).exists());
            assert!(
                fs::read_dir(root)
                    .unwrap()
                    .flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with(&format!("{name}.invalid-")))
            );
        }
        for name in ["settings.json", "pairing-blocks.cbor"] {
            assert_eq!(fs::read(root.join(name)).unwrap(), b"before");
        }
        let original = oink_network::identity::Identity::load_or_create(root).unwrap();
        assert!(notice(root, false).unwrap());
        assert!(notice(root, true).unwrap());
        prepare(root).unwrap();
        assert!(!notice(root, false).unwrap());
        assert_eq!(
            original.id(),
            oink_network::identity::Identity::load_existing(root).unwrap().id()
        );
    }
}
