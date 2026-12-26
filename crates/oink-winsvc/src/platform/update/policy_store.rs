//! Only the service may rebuild a malformed machine policy. Workers can already
//! own the maintenance lock and must leave the journal and policy untouched.
use super::{Error, MachinePolicy, installed, now, protected};
use std::{fs, path::Path};

const LIVE: &str = "policy.json";
const STAGED: &str = "policy.rebuilding";
const LIMIT: u64 = 65536;

pub(super) fn load(repair: bool) -> Result<MachinePolicy, Error> {
    let dir = protected::maintenance().map_err(|_| Error::Storage)?;
    // Keep the validated directory pinned through all name-based operations.
    let _dir = protected::open_one(&dir, true).map_err(|_| Error::Storage)?;
    let read = |path: &Path| protected::read(path, LIMIT);
    match inspect(&dir, &read)? {
        Ok(policy) => return Ok(policy),
        Err(_) if !repair || exists(&dir.join("pending.json"))? => return Err(Error::Metadata),
        Err(_) => {}
    }
    let _lock = protected::lock()?;
    rebuild(&dir, read, protected::write, || {
        // Resolve the floor under the lock: an MSI may have completed since
        // the first read. A packaged service also carries its own build.
        installed().map(|receipt| receipt.build).or_else(|error| {
            option_env!("OINK_RELEASE_BUILD")
                .and_then(|s| s.parse().ok())
                .filter(|build| *build > 0)
                .ok_or(error)
        })
    })
}

fn exists(path: &Path) -> Result<bool, Error> {
    // symlink_metadata sees dangling reparse points too. They must reach the
    // protected handle checks instead of being treated as missing files.
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Error::Storage),
    }
}

fn inspect(
    dir: &Path,
    read: &impl Fn(&Path) -> Result<Vec<u8>, Error>,
) -> Result<Result<MachinePolicy, &'static str>, Error> {
    let path = dir.join(LIVE);
    if !exists(&path)? {
        // After archiving the original, a crash can leave just the protected
        // staged policy. Never let a worker mistake this gap for a new install.
        return Ok(if exists(&dir.join(STAGED))? {
            Err("interrupted_rebuild")
        } else {
            Ok(MachinePolicy::default())
        });
    }
    let bytes = read(&path)?;
    // Use the same strict parser as the released worker, including duplicate
    // key rejection. A second parse on failure supplies the log category.
    Ok(oink_update::feed::strict_json(&bytes).map_err(|_| {
        match serde_json::from_slice::<MachinePolicy>(&bytes)
            .err()
            .map(|e| e.classify())
        {
            Some(serde_json::error::Category::Syntax) => "syntax",
            Some(serde_json::error::Category::Eof) => "unexpected_eof",
            Some(serde_json::error::Category::Data) | None => "schema_or_duplicate_key",
            Some(serde_json::error::Category::Io) => "json_io",
        }
    }))
}

fn backup_name(name: &str) -> bool {
    name.strip_prefix("policy.invalid-")
        .and_then(|n| n.strip_suffix(".json"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

// Called under the maintenance lock. Recheck both the bytes and the journal
// because another owner may have repaired the policy or started an update.
fn rebuild(
    dir: &Path,
    read: impl Fn(&Path) -> Result<Vec<u8>, Error>,
    write: impl Fn(&Path, &[u8]) -> Result<(), Error>,
    floor: impl FnOnce() -> Result<u64, Error>,
) -> Result<MachinePolicy, Error> {
    let category = match inspect(dir, &read)? {
        Ok(policy) => return Ok(policy),
        Err(category) => category,
    };
    if exists(&dir.join("pending.json"))? {
        return Err(Error::Metadata);
    }
    let live = dir.join(LIVE);
    let staged = dir.join(STAGED);
    let mut backups = Vec::new();
    for entry in fs::read_dir(dir).map_err(|_| Error::Storage)? {
        let path = entry.map_err(|_| Error::Storage)?.path();
        if path.file_name().and_then(|n| n.to_str()).is_some_and(backup_name) {
            read(&path)?;
            backups.push(path);
        }
    }
    let original_present = exists(&live)?;
    if !original_present {
        // Only resume if the sole backup actually contains invalid policy
        // bytes. An unrelated staged file is not a reason to create policy.
        let [backup] = backups.as_slice() else {
            return Err(Error::Storage);
        };
        if oink_update::feed::strict_json::<MachinePolicy>(&read(backup)?).is_ok() {
            return Err(Error::Storage);
        }
    }
    let policy = MachinePolicy {
        successful_build: floor()?,
        ..Default::default()
    };
    if exists(&staged)? {
        read(&staged)?;
    }
    let bytes = serde_json::to_vec(&policy).map_err(|_| Error::Metadata)?;
    write(&staged, &bytes)?;
    let backup = if original_present {
        // Remove only previously validated backups while the original still
        // exists. A crash after its rename leaves STAGED and the new backup.
        for old in backups {
            fs::remove_file(old).map_err(|_| Error::Storage)?;
        }
        let backup = dir.join(format!("policy.invalid-{}.json", now()));
        protected::rename_durable(&live, &backup)?;
        backup
    } else if let [backup] = backups.as_slice() {
        backup.clone()
    } else {
        return Err(Error::Storage);
    };
    protected::rename_durable(&staged, &live)?;
    tracing::warn!(backup = %backup.file_name().unwrap().to_string_lossy(), category, "rebuilt invalid machine update policy");
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read(path: &Path) -> Result<Vec<u8>, Error> {
        fs::read(path).map_err(|_| Error::Storage)
    }
    fn write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
        fs::write(path, bytes).map_err(|_| Error::Storage)
    }

    #[test]
    fn invalid_policy_rebuilds_once_and_rotates_only_its_own_backup() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        write(&dir.join("policy.invalid-custom.json"), b"unrelated").unwrap();
        for invalid in [b"{".as_slice(), br#"{"unknown":true}"#, br#"{"policy":{},"policy":{}}"#] {
            write(&dir.join(LIVE), invalid).unwrap();
            let policy = rebuild(dir, read, write, || Ok(400093)).unwrap();
            assert_eq!(policy.successful_build, 400093);
            assert!(policy.watermarks.is_empty() && policy.quarantine.is_empty());
            assert_eq!(inspect(dir, &read).unwrap().unwrap().successful_build, 400093);
            let backups: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| backup_name(p.file_name().unwrap().to_str().unwrap()))
                .collect();
            assert_eq!(backups.len(), 1);
            assert_eq!(read(&backups[0]).unwrap(), invalid);
        }
        assert_eq!(read(&dir.join("policy.invalid-custom.json")).unwrap(), b"unrelated");
    }

    #[test]
    fn storage_error_or_pending_journal_never_rewrites() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        write(&dir.join(LIVE), b"bad").unwrap();
        let no_write = |_: &Path, _: &[u8]| panic!("unexpected write");
        assert!(matches!(
            rebuild(dir, |_| Err(Error::Storage), no_write, || panic!()),
            Err(Error::Storage)
        ));
        write(&dir.join("pending.json"), b"journal").unwrap();
        assert!(matches!(
            rebuild(dir, read, no_write, || panic!()),
            Err(Error::Metadata)
        ));
        assert_eq!(read(&dir.join("pending.json")).unwrap(), b"journal");
        assert_eq!(read(&dir.join(LIVE)).unwrap(), b"bad");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }

    #[test]
    fn interruption_between_renames_preserves_the_backup_and_build_floor() {
        let directory = tempfile::tempdir().unwrap();
        let dir = directory.path();
        write(&dir.join("policy.invalid-1.json"), b"bad").unwrap();
        write(&dir.join(STAGED), b"staged").unwrap();
        assert!(inspect(dir, &read).unwrap().is_err());
        assert_eq!(
            rebuild(dir, read, write, || Ok(400093)).unwrap().successful_build,
            400093
        );
        assert_eq!(read(&dir.join("policy.invalid-1.json")).unwrap(), b"bad");
        assert!(!exists(&dir.join(STAGED)).unwrap());
    }
}
