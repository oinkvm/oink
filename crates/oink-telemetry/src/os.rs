//! OS metadata is part of the build at capture time. Only crash reports can
//! carry an exact version. Performance measurements use the broad variants.
use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum OsVersionClass {
    Windows10,
    Windows11,
    MacOSMajor(u8),
    Unknown,
    WindowsBuild {
        major: u32,
        minor: u32,
        build: u32,
        ubr: u32,
    },
    #[serde(rename = "macos_build")]
    MacOSBuild {
        major: u8,
        minor: u8,
        patch: Option<u8>,
        build: MacBuildId,
    },
}

impl OsVersionClass {
    pub fn broad(self) -> Self {
        match self {
            Self::WindowsBuild { major, build, .. } => Self::windows_class(major, build),
            Self::MacOSBuild { major, .. } => Self::MacOSMajor(major),
            other => other,
        }
    }

    pub fn windows_class(major: u32, build: u32) -> Self {
        match major {
            10 if build >= 22000 => Self::Windows11,
            10 => Self::Windows10,
            _ => Self::Unknown,
        }
    }

    pub fn macos(version: &str, build: Option<&str>) -> Self {
        fn component(s: &str) -> Option<u8> {
            if s.bytes().all(|b| b.is_ascii_digit()) {
                s.parse().ok()
            } else {
                None
            }
        }
        let mut parts = version.split('.');
        let Some(major) = parts.next().and_then(component) else {
            return Self::Unknown;
        };
        let broad = Self::MacOSMajor(major);
        let (Some(minor), Some(build)) = (parts.next().and_then(component), build.and_then(MacBuildId::parse)) else {
            return broad;
        };
        let patch = match parts.next() {
            Some(part) => match component(part) {
                Some(patch) if parts.next().is_none() => Some(patch),
                _ => return broad,
            },
            None => None,
        };
        Self::MacOSBuild {
            major,
            minor,
            patch,
            build,
        }
    }
}

/// Darwin build identifier, e.g. 25A354 or 25B5046f. Keep the validated bytes
/// inline so a panic hook only needs to copy them into its fixed-size record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MacBuildId([u8; 12]);
impl MacBuildId {
    pub fn parse(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        if !(4..=12).contains(&bytes.len())
            || !bytes[..2].iter().all(u8::is_ascii_digit)
            || !bytes[2].is_ascii_uppercase()
        {
            return None;
        }
        let end = bytes.len() - usize::from(bytes.last()?.is_ascii_lowercase());
        if end <= 3 || !bytes[3..end].iter().all(u8::is_ascii_digit) {
            return None;
        }
        let mut out = [0; 12];
        out[..bytes.len()].copy_from_slice(bytes);
        Some(Self(out))
    }

    pub fn padded_bytes(&self) -> &[u8; 12] {
        &self.0
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0)
            .expect("ASCII build identifier")
            .trim_end_matches('\0')
    }
}
impl Serialize for MacBuildId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}
impl<'de> Deserialize<'de> for MacBuildId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).ok_or_else(|| serde::de::Error::custom("invalid macOS build"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stored_os_rejects_unrelated_fields_and_preserves_old_grants() {
        assert_eq!(
            serde_json::to_value(OsVersionClass::MacOSMajor(14)).unwrap(),
            serde_json::json!({"mac_o_s_major":14})
        );
        for invalid in [
            serde_json::json!({"windows_build":{"major":10,"minor":0,"build":26100,"ubr":1,"host":"private"}}),
            serde_json::json!({"windows_build":{"major":10,"minor":0,"build":26100,"ubr":"private"}}),
            serde_json::json!({"macos_build":{"major":27,"minor":2,"build":"26A1234","user":"private"}}),
        ] {
            assert!(serde_json::from_value::<OsVersionClass>(invalid).is_err());
        }
    }

    #[test]
    fn macos_version_is_numeric_and_build_has_a_closed_format() {
        for invalid in ["27.1.beta", "27.2.1.9", "27.300", "27.-2", "27.1/secret", "27"] {
            assert_eq!(
                OsVersionClass::macos(invalid, Some("26A1234")),
                OsVersionClass::MacOSMajor(27)
            );
        }
        for invalid in [
            "",
            "26a1234",
            "26C",
            "26C123x9",
            "26C1234567890",
            "26C123/secret",
            "26C12\0",
            "filename",
        ] {
            assert_eq!(
                OsVersionClass::macos("27.1", Some(invalid)),
                OsVersionClass::MacOSMajor(27)
            );
        }
        assert_eq!(OsVersionClass::macos("27.1", None), OsVersionClass::MacOSMajor(27));
        assert_eq!(OsVersionClass::macos("not a version", None), OsVersionClass::Unknown);
        let version = OsVersionClass::macos("27.2", Some("26C1234a"));
        // File Provider echoes the Codable grant. Swift omits nil patch.
        let echoed = serde_json::json!({"macos_build":{"major":27,"minor":2,"build":"26C1234a"}});
        assert_eq!(serde_json::from_value::<OsVersionClass>(echoed).unwrap(), version);
        assert_eq!(version.broad(), OsVersionClass::MacOSMajor(27));
    }
}
