//! The query selects the index layout for the whole mode table. On Windows
//! 11 26300 (#171), an aware query returned packed source indices 1 and 3
//! with PATH_SUPPORT_VIRTUAL_MODE clear. That read-only capability can vary
//! per path. Neither it nor a saved capability selects the wire layout.
use crate::DisplayError;
use windows::Win32::{Devices::Display::*, Graphics::Gdi::DISPLAYCONFIG_PATH_ACTIVE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModeFormat {
    Whole,
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Indices {
    pub source: usize,
    pub target: usize,
    pub desktop: Option<usize>,
}

const INVALID: u32 = 0xffff;

fn invalid(reason: impl std::fmt::Display) -> DisplayError {
    DisplayError::Platform(format!("Windows display modes: {reason}"))
}

impl ModeFormat {
    pub(super) fn from_query(flags: QUERY_DISPLAY_CONFIG_FLAGS) -> Self {
        if flags.0 & QDC_VIRTUAL_MODE_AWARE.0 != 0 {
            Self::Split
        } else {
            Self::Whole
        }
    }

    pub(super) fn submission(self, operation: SET_DISPLAY_CONFIG_FLAGS) -> SET_DISPLAY_CONFIG_FLAGS {
        let flags = operation | SDC_USE_SUPPLIED_DISPLAY_CONFIG;
        match self {
            Self::Split => flags | SDC_VIRTUAL_MODE_AWARE,
            Self::Whole => flags,
        }
    }

    fn decode(self, path: &DISPLAYCONFIG_PATH_INFO) -> Indices {
        // SAFETY: both views of each initialized union occupy one u32.
        let (s, t) = unsafe {
            (
                path.sourceInfo.Anonymous.modeInfoIdx,
                path.targetInfo.Anonymous.modeInfoIdx,
            )
        };
        match self {
            Self::Whole => Indices {
                source: s as usize,
                target: t as usize,
                desktop: None,
            },
            Self::Split => Indices {
                source: (s >> 16) as usize,
                target: (t >> 16) as usize,
                desktop: (t & INVALID != INVALID).then_some((t & INVALID) as usize),
            },
        }
    }

    pub(super) fn encode(self, path: &mut DISPLAYCONFIG_PATH_INFO, indices: Indices) -> Result<(), DisplayError> {
        let limit = self.limit();
        if indices.source >= limit || indices.target >= limit || indices.desktop.is_some_and(|i| i >= limit) {
            return Err(invalid("unrepresentable mode index"));
        }
        let source = indices.source as u32;
        let target = indices.target as u32;
        let (s, t) = match self {
            Self::Whole if indices.desktop.is_some() => {
                return Err(invalid("desktop image requires virtual awareness"));
            }
            Self::Whole => (source, target),
            // An explicit source mode leaves cloneGroupId unspecified.
            Self::Split => (
                (source << 16) | INVALID,
                (target << 16) | indices.desktop.map_or(INVALID, |i| i as u32),
            ),
        };
        path.sourceInfo.Anonymous.modeInfoIdx = s;
        path.targetInfo.Anonymous.modeInfoIdx = t;
        Ok(())
    }

    fn limit(self) -> usize {
        match self {
            Self::Whole => u32::MAX as usize,
            Self::Split => INVALID as usize,
        }
    }

    fn mode(
        self,
        modes: &[DISPLAYCONFIG_MODE_INFO],
        index: usize,
        kind: DISPLAYCONFIG_MODE_INFO_TYPE,
        name: &str,
    ) -> Result<(), DisplayError> {
        if index >= self.limit() || index >= modes.len() {
            return Err(invalid(format!(
                "{self:?} {name} index {index} invalid for {} modes",
                modes.len()
            )));
        }
        if modes[index].infoType != kind {
            return Err(invalid(format!("{self:?} {name} index {index} has wrong mode type")));
        }
        Ok(())
    }

    // Observation needs only the source. Capture and submission require a
    // complete path, including its target and any referenced desktop image.
    pub(super) fn source(
        self,
        path: &DISPLAYCONFIG_PATH_INFO,
        modes: &[DISPLAYCONFIG_MODE_INFO],
    ) -> Result<usize, DisplayError> {
        if path.flags & DISPLAYCONFIG_PATH_ACTIVE == 0 {
            return Err(invalid("inactive path in active configuration"));
        }
        let index = self.decode(path).source;
        self.mode(modes, index, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, "source")?;
        let m = &modes[index];
        if m.id != path.sourceInfo.id || m.adapterId != path.sourceInfo.adapterId {
            return Err(invalid(format!("source index {index} adapter or ID mismatch")));
        }
        Ok(index)
    }

    pub(super) fn checked(
        self,
        path: &DISPLAYCONFIG_PATH_INFO,
        modes: &[DISPLAYCONFIG_MODE_INFO],
    ) -> Result<Indices, DisplayError> {
        self.source(path, modes)?;
        let indices = self.decode(path);
        self.mode(modes, indices.target, DISPLAYCONFIG_MODE_INFO_TYPE_TARGET, "target")?;
        let t = &modes[indices.target];
        if t.id != path.targetInfo.id || t.adapterId != path.targetInfo.adapterId {
            return Err(invalid(format!(
                "target index {} adapter or ID mismatch",
                indices.target
            )));
        }
        if let Some(index) = indices.desktop {
            self.mode(modes, index, DISPLAYCONFIG_MODE_INFO_TYPE_DESKTOP_IMAGE, "desktop")?;
            let d = &modes[index];
            if (d.id != path.sourceInfo.id || d.adapterId != path.sourceInfo.adapterId)
                && (d.id != path.targetInfo.id || d.adapterId != path.targetInfo.adapterId)
            {
                return Err(invalid(format!("desktop index {index} adapter or ID mismatch")));
            }
        }
        Ok(indices)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_controls_both_operations_and_zero_is_a_valid_index() {
        for (flags, format) in [
            (0x02, ModeFormat::Whole),
            (0x42, ModeFormat::Whole),
            (0x12, ModeFormat::Split),
            (0x52, ModeFormat::Split),
        ] {
            assert_eq!(ModeFormat::from_query(QUERY_DISPLAY_CONFIG_FLAGS(flags)), format);
            for operation in [SDC_VALIDATE, SDC_APPLY] {
                let actual = format.submission(operation);
                assert_eq!(actual.0 & SDC_VIRTUAL_MODE_AWARE.0 != 0, format == ModeFormat::Split);
                assert_eq!(
                    actual.0 & !SDC_VIRTUAL_MODE_AWARE.0,
                    operation.0 | SDC_USE_SUPPLIED_DISPLAY_CONFIG.0
                );
            }
        }
        let mut path = DISPLAYCONFIG_PATH_INFO::default();
        let indices = Indices {
            source: 1,
            target: 2,
            desktop: Some(0),
        };
        assert!(ModeFormat::Whole.encode(&mut path, indices).is_err());
        ModeFormat::Split.encode(&mut path, indices).unwrap();
        assert_eq!(ModeFormat::Split.decode(&path), indices);
        for invalid in [
            Indices {
                source: 0xffff,
                ..indices
            },
            Indices {
                target: 0xffff,
                ..indices
            },
            Indices {
                desktop: Some(0xffff),
                ..indices
            },
        ] {
            assert!(ModeFormat::Split.encode(&mut path, invalid).is_err());
        }
        path.sourceInfo.Anonymous.modeInfoIdx = (23 << 16) | 5;
        assert_eq!(ModeFormat::Split.decode(&path).source, 23);
    }
}
