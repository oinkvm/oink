//! Windows path validation shared by MSI inspection and installed inventory.
use crate::Error;

pub fn validate_path(path: &str) -> Result<(), Error> {
    // Product resource names are deliberately ASCII. This excludes Unicode aliasing
    // and normalization collisions rather than guessing NTFS normalization rules.
    if path.is_empty() || path.len() > 240 || !path.is_ascii() || path.contains('\\') || path.contains(':') {
        return Err(Error::Metadata);
    }
    for part in path.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with('.')
            || part.ends_with(' ')
            || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::Metadata);
        }
        let stem = part.split('.').next().unwrap().to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ((stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.len() == 4
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(Error::Metadata);
        }
    }
    if path == "files.json" || path.starts_with("maintenance/") || path == "installed.json" {
        return Err(Error::Metadata);
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_windows_path_aliases() {
        for path in [
            "../a",
            "/a",
            "C:/a",
            "a:stream",
            "a\\b",
            "CON.txt",
            "com1",
            "a/../b",
            "a.",
            "a ",
            "a//b",
            "é.exe",
            "maintenance/policy.json",
            "installed.json",
        ] {
            assert!(validate_path(path).is_err(), "{path}");
        }
        assert!(validate_path("resources/en-US.json").is_ok());
    }
}
