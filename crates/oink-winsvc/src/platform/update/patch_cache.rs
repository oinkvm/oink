//! Windows Installer baseline cache handling for a verified same-product MSI repair.
use super::super::{Handle, check, denied};
use super::{msi, protected};
use oink_update::{Error, feed};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    ptr,
};
use windows_sys::Win32::Storage::FileSystem::*;

fn packed_product_code(code: &str) -> Result<String, Error> {
    let code = match (code.strip_prefix('{'), code.strip_suffix('}')) {
        (Some(inner), Some(_)) => inner.strip_suffix('}').ok_or(Error::Metadata)?,
        (None, None) => code,
        _ => return Err(Error::Metadata),
    };
    if code.len() != 36
        || !code.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
    {
        return Err(Error::Metadata);
    }
    // Windows Installer reverses the first three textual GUID fields and
    // swaps the two digits of each remaining byte.
    let mut digits: Vec<_> = code.bytes().filter(|&b| b != b'-').collect();
    digits[..8].reverse();
    digits[8..12].reverse();
    digits[12..16].reverse();
    for pair in digits[16..].as_chunks_mut::<2>().0 {
        pair.swap(0, 1);
    }
    Ok(digits.into_iter().map(|b| char::from(b.to_ascii_uppercase())).collect())
}

fn literal_child(parent: &Path, name: &OsStr) -> io::Result<PathBuf> {
    let mut parts = Path::new(name).components();
    if parts.next() == Some(Component::Normal(name))
        && parts.next().is_none()
        && !name.encode_wide().any(|c| matches!(c, 0 | 47 | 58 | 92))
    {
        Ok(parent.join(name))
    } else {
        Err(denied())
    }
}

fn pin(path: &Path, directory: bool) -> io::Result<File> {
    let access = READ_CONTROL | FILE_READ_ATTRIBUTES | if directory { FILE_LIST_DIRECTORY } else { DELETE };
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    protected::inspect(&file, directory)?;
    Ok(file)
}

fn storage(error: io::Error) -> Error {
    tracing::error!(%error, "MSI baseline cache preflight failed");
    Error::Storage
}

/// Caller holds maintenance.lock and has pinned and checked the complete MSI.
pub(super) fn scrub(
    installer: &Path,
    inventory: &msi::Inventory,
    files: impl FnOnce() -> Result<msi::FileEntries, Error>,
    mut prove_hash: impl FnMut(&str, &str) -> bool,
) -> Result<(), Error> {
    let product = packed_product_code(&inventory.product_code)?;
    let product_dir = installer.join("$PatchCache$").join("Managed").join(&product);
    if !product_dir.is_absolute()
        || !matches!(product_dir.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
    {
        return Err(Error::Policy);
    }
    // A verbatim path prevents Win32 device-name and trailing-character
    // normalization. Pin each component through the product root, with no
    // write/delete sharing and no reparse traversal. Skip the drive root.
    let product_dir = PathBuf::from(format!(r"\\?\{}", product_dir.to_str().ok_or(Error::Storage)?));
    let ancestors: Vec<_> = product_dir.ancestors().filter(|path| path.parent().is_some()).collect();
    let mut pins = Vec::with_capacity(ancestors.len());
    for directory in ancestors.into_iter().rev() {
        match pin(directory, true) {
            Ok(handle) => pins.push(handle),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(storage(error)),
        }
    }
    let files = files()?;
    for version in fs::read_dir(&product_dir).map_err(storage)? {
        let version = version.map_err(storage)?.file_name();
        let directory = literal_child(&product_dir, &version).map_err(storage)?;
        let _version = pin(&directory, true).map_err(storage)?;
        // Finish enumeration before changing the directory underneath it.
        let leaves = fs::read_dir(&directory)
            .map_err(storage)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()
            .map_err(storage)?;
        for name in leaves {
            let found = name.to_str().and_then(|name| files.get(name));
            let expected =
                found.and_then(|(name, length)| Some((name.as_str(), *length, inventory.hashes.get(name)?.as_str())));
            let path = literal_child(&directory, &name).map_err(storage)?;
            scrub_leaf(&path, expected, &mut prove_hash).map_err(storage)?;
        }
    }
    tracing::info!(%product, "verified MSI repair baseline cache");
    Ok(())
}

fn hash(file: &File, length: u64) -> io::Result<String> {
    // Reopen the same verified file for data access. A failed read may still
    // allow deletion through the original metadata handle.
    // SAFETY: live owned handle and fixed read-only reopen flags.
    let handle = Handle::new(unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            FILE_READ_DATA,
            FILE_SHARE_READ | FILE_SHARE_DELETE,
            0,
        )
    })?;
    // SAFETY: transfer the one owned kernel handle to File.
    let reader = unsafe { File::from_raw_handle(handle.0) };
    std::mem::forget(handle);
    let mut digest = Sha256::new();
    if io::copy(&mut reader.take(length + 1), &mut digest)? != length {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    Ok(feed::hex(&digest.finalize()))
}

fn eviction_reason(
    actual_length: u64,
    expected: Option<(u64, &str)>,
    read_hash: impl FnOnce() -> io::Result<String>,
) -> Option<&'static str> {
    let Some((expected_length, expected_hash)) = expected else {
        return Some("no_matching_package_file");
    };
    if actual_length != expected_length {
        return Some("length_mismatch");
    }
    match read_hash() {
        Ok(actual) if actual == expected_hash => None,
        Ok(_) => Some("hash_mismatch"),
        Err(_) => Some("read_failed"),
    }
}

fn scrub_leaf(
    path: &Path,
    expected: Option<(&str, u64, &str)>,
    prove_hash: &mut impl FnMut(&str, &str) -> bool,
) -> io::Result<()> {
    let file = pin(path, false)?;
    let length = file.metadata()?.len();
    let reason = eviction_reason(length, expected.map(|(_, length, hash)| (length, hash)), || {
        hash(&file, length)
    })
    .or_else(|| {
        let (name, _, sha256) = expected?;
        (!prove_hash(name, sha256)).then_some("package_hash_unproven")
    });
    let Some(reason) = reason else {
        return Ok(());
    };
    // Unlink through the validated handle. POSIX disposition removes the
    // namespace entry on close even if an existing reader still pins the bytes.
    // Do not clear file attributes or follow a pathname for deletion.
    protected::inspect(&file, false)?;
    let disposition = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: verified live DELETE handle and initialized disposition record.
    check(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            ptr::addr_of!(disposition).cast(),
            size_of_val(&disposition) as u32,
        )
    })?;
    drop(file);
    tracing::info!(file = %path.file_name().unwrap_or_default().to_string_lossy(), length, reason, "removed unverified MSI baseline cache file");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRODUCT: &str = "{01234567-89ab-cdef-0123-456789abcdef}";
    const OTHER: &str = "{12345678-9abc-def0-1234-56789abcdef0}";

    #[test]
    fn compresses_only_literal_product_codes() {
        assert_eq!(
            packed_product_code(PRODUCT).unwrap(),
            "76543210BA98FEDC1032547698BADCFE"
        );
        for invalid in [
            "{01234567-89ab-cdef-0123-456789abcdef",
            "{01234567-89ab-cdef-0123-456789abcdeg}",
            "0123456789abcdef0123456789abcdef",
            r"..\01234567-89ab-cdef-0123-456789abcdef",
        ] {
            assert_eq!(packed_product_code(invalid), Err(Error::Metadata));
        }
    }

    #[test]
    fn retains_only_identical_readable_package_entries() {
        let expected = feed::hex(&Sha256::digest(b"safe"));
        let zeros = feed::hex(&Sha256::digest([0; 4]));
        let file = Some((4, expected.as_str()));
        assert_eq!(eviction_reason(4, file, || Ok(expected.clone())), None);
        assert_eq!(eviction_reason(4, file, || Ok(zeros)), Some("hash_mismatch"));
        assert_eq!(eviction_reason(2, file, || unreachable!()), Some("length_mismatch"));
        assert_eq!(
            eviction_reason(4, None, || unreachable!()),
            Some("no_matching_package_file")
        );
        assert_eq!(eviction_reason(4, file, || Err(denied())), Some("read_failed"));
    }

    #[test]
    fn rejects_ambiguous_child_names() {
        let parent = Path::new(r"C:\cache");
        for invalid in [
            "",
            ".",
            "..",
            r"..\other",
            "C:other",
            "leaf:stream",
            "leaf/other",
            r"leaf\other",
        ] {
            assert!(literal_child(parent, OsStr::new(invalid)).is_err(), "{invalid:?}");
        }
        assert_eq!(
            literal_child(parent, OsStr::new("CredentialProviderDll")).unwrap(),
            parent.join("CredentialProviderDll")
        );
    }

    #[test]
    #[ignore = "requires SYSTEM on a disposable Windows VM"]
    fn native_scrub_scopes_cache_and_rejects_links() {
        protected::system().unwrap();
        let windows = std::env::var_os("SystemRoot").unwrap();
        let temp = tempfile::Builder::new()
            .prefix("oink-patch-cache-")
            .tempdir_in(windows)
            .unwrap();
        let managed = temp.path().join("$PatchCache$").join("Managed");
        let product = managed.join(packed_product_code(PRODUCT).unwrap());
        let version = product.join("1.0.0");
        let older = product.join("0.9.0");
        let other = managed.join(packed_product_code(OTHER).unwrap()).join("1.0.0");
        for directory in [&version, &older, &other] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(version.join("Good"), b"safe").unwrap();
        fs::write(version.join("Zero"), [0; 4]).unwrap();
        fs::write(older.join("Zero"), b"safe").unwrap();
        fs::write(older.join("Short"), b"x").unwrap();
        fs::write(older.join("Unknown"), b"extra").unwrap();
        fs::write(other.join("Zero"), b"other product").unwrap();
        let inventory = msi::Inventory {
            product_code: PRODUCT.into(),
            build: 1,
            hashes: [("file.dll".into(), feed::hex(&Sha256::digest(b"safe")))].into(),
        };
        let run = || {
            scrub(
                temp.path(),
                &inventory,
                || {
                    Ok(["Good", "Zero", "Short"]
                        .map(|id| (id.into(), ("file.dll".into(), 4)))
                        .into())
                },
                |_, _| true,
            )
        };
        run().unwrap();
        run().unwrap();
        assert_eq!(fs::read(version.join("Good")).unwrap(), b"safe");
        assert_eq!(fs::read(older.join("Zero")).unwrap(), b"safe");
        for path in [version.join("Zero"), older.join("Short"), older.join("Unknown")] {
            assert!(!path.exists(), "left {} in cache", path.display());
        }
        assert_eq!(fs::read(other.join("Zero")).unwrap(), b"other product");
        let hard = version.join("Hard");
        fs::hard_link(other.join("Zero"), &hard).unwrap();
        assert_eq!(run(), Err(Error::Storage));
        assert!(hard.exists());
        fs::rename(&hard, other.join("Hard")).unwrap();
        let link = product.join("2.0.0");
        std::os::windows::fs::symlink_dir(&other, &link).unwrap();
        assert_eq!(run(), Err(Error::Storage));
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read(other.join("Zero")).unwrap(), b"other product");
    }
}
