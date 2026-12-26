//! Local unplugged geometry. Owner preferences are stored separately; an entry
//! is removed only after its screen appears in the durably applied layout.
use crate::config::store::StoreError;
use base64::Engine;
use oink_display::{
    DisplayInfo,
    layout::{Layout, native_translation},
};
use oink_foundation::{DeviceId, Point, Rect};
use oink_protocol::v1::{self, dto, schema::WireDto};
use std::{io::Read, path::Path};

pub const DETACHED_FILE: &str = "detached-screens.json";
pub const MAX_DETACHED: usize = 8;
const MAX_BYTES: usize = 1024 * 1024;

/// Schema1 JSON envelope: screens [{placement_cbor:<base64 ScreenPlacement>,
/// last_seen_ms:u64}]. JSON entry/envelope extras and retained CBOR are preserved.
#[derive(Clone, Debug, PartialEq)]
pub struct DetachedScreen {
    pub placement: dto::ScreenPlacement,
    pub last_seen_ms: u64,
    extra: serde_json::Map<String, serde_json::Value>,
}
/// Only the local owner's frame, for the duration of a partial desktop.
/// Subtracting and adding a scaled offset need not return the same f64.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NativeFrame {
    pub device: DeviceId,
    pub origin: Point,
    pub scale: f64,
    pub screens: std::collections::BTreeMap<String, Rect>,
    /// A different live placement means the user or another edit took over.
    pub expected_origin: Point,
    /// Primary changes alone must never authorize a Windows arrangement write.
    #[serde(default)]
    pub missing: bool,
    /// All original paths are back but at least one native extent differs.
    #[serde(default)]
    pub waiting_for_mode: bool,
}

impl NativeFrame {
    pub(crate) fn matches_sizes(&self, displays: &[DisplayInfo]) -> bool {
        displays.len() == self.screens.len()
            && displays.iter().all(|d| {
                self.screens
                    .get(&d.key)
                    .is_some_and(|r| r.w == d.bounds.w && r.h == d.bounds.h)
            })
    }

    /// Only the same complete desktop can recover its prior relative positions.
    /// Keep the currently selected primary at zero, even during a staged wake.
    #[cfg(any(windows, test))]
    pub(crate) fn wake_origins(
        &self,
        current: &oink_display::arrangement::NativeConfiguration,
    ) -> Option<Vec<oink_display::arrangement::NativeOrigin>> {
        use oink_display::arrangement::NativeOrigin;
        if !self.missing || current.sources().count() != self.screens.len() {
            return None;
        }
        let primary = current.sources().find(|d| d.primary)?;
        let anchor = self.screens.get(&primary.key)?;
        let origins = current
            .sources()
            .map(|d| {
                let old = self.screens.get(&d.key)?;
                (old.w == d.bounds.w && old.h == d.bounds.h).then(|| NativeOrigin {
                    key: d.key.clone(),
                    origin: Point::new(old.x - anchor.x, old.y - anchor.y),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        current.with_origins(&origins).ok()?;
        let changed = current
            .sources()
            .zip(&origins)
            .any(|(d, o)| d.bounds.x != o.origin.x || d.bounds.y != o.origin.y);
        changed.then_some(origins)
    }

    /// The owner already validated this move against the complete desktop.
    /// Unplug can interrupt the OS transaction before its result is enumerated.
    /// Keep that edit local to this excursion, never publish requested geometry.
    pub(super) fn interrupted_move(
        &mut self,
        origins: &[oink_display::arrangement::NativeOrigin],
        observed: &[DisplayInfo],
    ) {
        if origins.len() != self.screens.len()
            || observed.len() >= origins.len()
            || !origins.iter().all(|o| self.screens.contains_key(&o.key))
            || !observed.iter().all(|d| self.screens.contains_key(&d.key))
        {
            return;
        }
        for o in origins {
            if let Some(r) = self.screens.get_mut(&o.key) {
                r.x = o.origin.x;
                r.y = o.origin.y;
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DetachedScreens {
    pub(super) frame: Option<NativeFrame>,
    pub screens: Vec<DetachedScreen>,
    extra: serde_json::Map<String, serde_json::Value>,
}
impl DetachedScreens {
    /// Keep an exact reference through a partial desktop, including an
    /// empty observation and a staged wake with the temporary primary still
    /// selected. A manual edit invalidates the expected live transform.
    pub(super) fn observe_frame(
        &mut self,
        device: DeviceId,
        origin: Point,
        scale: f64,
        before: &Layout,
        displays: &[DisplayInfo],
    ) -> Option<Point> {
        if self
            .frame
            .as_ref()
            .is_some_and(|f| f.device != device || f.expected_origin != origin || f.scale != scale)
        {
            self.frame = None;
        }
        let native = before.screens.iter().filter(|s| s.id.device == device);
        let count = native.clone().count();
        let has_common = native.clone().any(|s| displays.iter().any(|d| s.id.display == d.key));
        // Primary selection and path removal can be separate observations.
        let primary_changed = count == displays.len()
            && native
                .clone()
                .any(|s| s.primary && displays.iter().any(|d| d.key == s.id.display && !d.is_primary));
        if self.frame.is_none() && (count > displays.len() || primary_changed) {
            self.frame = Some(NativeFrame {
                device,
                origin,
                scale,
                screens: native.map(|s| (s.id.display.clone(), s.local)).collect(),
                expected_origin: origin,
                missing: false,
                waiting_for_mode: false,
            });
        }
        let frame = self.frame.as_mut()?;
        frame.missing |= displays.len() < frame.screens.len();
        let shift = native_translation(
            displays
                .iter()
                .filter_map(|d| frame.screens.get(&d.key).map(|old| (*old, d.bounds))),
        );
        let same_ids = displays.iter().all(|d| frame.screens.contains_key(&d.key));
        let full = same_ids && displays.len() == frame.screens.len();
        // Windows can re-enable a hidden target as the sole desktop, then
        // align its top edge with the returning primary. That relative edit
        // belongs to the secondary. Anchoring to the temporary primary would
        // transfer its old vertical offset to the entire desktop.
        let anchor_back = displays.iter().any(|d| {
            d.is_primary
                && d.bounds.x == 0.
                && d.bounds.y == 0.
                && frame.screens.get(&d.key).is_some_and(|r| r.x == 0. && r.y == 0.)
        });
        let previous = |d: &DisplayInfo| {
            before
                .screens
                .iter()
                .find(|s| s.id.device == device && s.id.display == d.key)
                .map(|s| s.local)
        };
        let unchanged = count == displays.len() && displays.iter().all(|d| previous(d) == Some(d.bounds));
        // An unchanged primary alone says nothing about a secondary that
        // came back at a temporary resolution. Keep using live rectangles
        // until all extents match, including across repeated observations.
        let waiting = frame.waiting_for_mode;
        let same_sizes = frame.matches_sizes(displays);
        frame.waiting_for_mode = frame.missing && full && !same_sizes;
        if frame.waiting_for_mode {
            // At fixed membership, primary and dimensions, a separate
            // position change establishes a new arrangement. Mode changes
            // themselves can also move origins and do not count as edits.
            let rearranged = waiting
                && !primary_changed
                && !unchanged
                && count == displays.len()
                && displays
                    .iter()
                    .all(|d| previous(d).is_some_and(|r| r.w == d.bounds.w && r.h == d.bounds.h));
            if rearranged {
                self.frame = None;
                return None;
            }
            return (anchor_back && !unchanged).then_some(frame.origin);
        }
        let original = full && (shift == Some(Point::default()) || (same_sizes && anchor_back));
        let restored = if original || displays.is_empty() {
            Some(frame.origin)
        } else if !has_common && displays.iter().any(|d| d.is_primary) {
            // With no live common screen, only a known monitor in the new
            // primary frame can establish where the desktop went.
            shift.map(|delta| Point::new(frame.origin.x - delta.x * scale, frame.origin.y - delta.y * scale))
        } else {
            None
        };
        // A full enumeration can still have the temporary primary and
        // Windows' reset offsets. Keep the anchor for the primary switch.
        let staged = cfg!(windows) && frame.missing && (count < displays.len() || unchanged || waiting) && same_sizes;
        if original || !same_ids || (full && shift.is_none() && !staged) {
            self.frame = None;
        }
        restored
    }

    pub fn remember(&mut self, placement: dto::ScreenPlacement, last_seen_ms: u64) -> Result<(), StoreError> {
        let id = placement.id()?;
        let extra = if let Some(index) = self.screens.iter().position(|s| {
            s.placement
                .id()
                .is_ok_and(|other| super::layout_wire::same_screen(&other, &id) == Ok(true))
        }) {
            self.screens.remove(index).extra
        } else {
            serde_json::Map::new()
        };
        self.screens.push(DetachedScreen {
            placement,
            last_seen_ms,
            extra,
        });
        self.screens.sort_by_key(|s| s.last_seen_ms);
        if self.screens.len() > MAX_DETACHED {
            self.screens.drain(..self.screens.len() - MAX_DETACHED);
        }
        Ok(())
    }
    pub fn find(&self, id: &dto::ScreenId) -> Option<&dto::ScreenPlacement> {
        self.screens
            .iter()
            .find(|s| {
                s.placement
                    .id()
                    .is_ok_and(|other| super::layout_wire::same_screen(&other, id) == Ok(true))
            })
            .map(|s| &s.placement)
    }
    pub fn applied(&mut self, ids: &[dto::ScreenId]) {
        self.screens.retain(|s| {
            s.placement.id().is_ok_and(|id| {
                !ids.iter()
                    .any(|other| super::layout_wire::same_screen(&id, other) == Ok(true))
            })
        });
    }
}
pub(crate) fn load_at_startup(path: &Path) -> Result<DetachedScreens, StoreError> {
    let mut state =
        crate::config::store::load_rebuild(path, || load(path), StoreError::malformed, |value| save(path, value))?;
    // Restart with a complete, different desktop ends mode negotiation.
    // A genuinely partial desktop still needs its pre-unplug frame.
    if state.frame.as_ref().is_some_and(|f| f.waiting_for_mode) {
        state.frame = None;
        save(path, &state)?;
    }
    Ok(state)
}

pub fn load(path: &Path) -> Result<DetachedScreens, StoreError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(DetachedScreens::default()),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(StoreError::LimitExceeded);
    }
    let mut extra: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&bytes).map_err(|_| StoreError::Invalid)?;
    crate::config::store::json_schema(extra.remove("schema").as_ref())?;
    let entries = extra.remove("screens").ok_or(StoreError::Invalid)?;
    let entries = entries.as_array().ok_or(StoreError::Invalid)?;
    if entries.len() > MAX_DETACHED {
        return Err(StoreError::LimitExceeded);
    }
    let mut screens = Vec::new();
    let mut ids = Vec::new();
    for entry in entries {
        let mut extra = entry.as_object().cloned().ok_or(StoreError::Invalid)?;
        let last_seen_ms = extra
            .remove("last_seen_ms")
            .and_then(|v| v.as_u64())
            .ok_or(StoreError::Invalid)?;
        let encoded = extra.remove("placement_cbor").ok_or(StoreError::Invalid)?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.as_str().ok_or(StoreError::Invalid)?)
            .map_err(|_| StoreError::Invalid)?;
        let placement = dto::ScreenPlacement::from_raw(v1::cbor::decode_map(&bytes, v1::limits::CONFIG_STATE)?)?;
        let id = placement.id()?;
        if ids
            .iter()
            .any(|other| super::layout_wire::same_screen(&id, other) == Ok(true))
        {
            return Err(StoreError::Invalid);
        }
        ids.push(id);
        screens.push(DetachedScreen {
            placement,
            last_seen_ms,
            extra,
        });
    }
    let frame = extra
        .remove("native_frame")
        .map(serde_json::from_value::<NativeFrame>)
        .transpose()
        .map_err(|_| StoreError::Invalid)?;
    if frame
        .as_ref()
        .is_some_and(|f| f.screens.is_empty() || f.screens.len() > 256 || f.scale <= 0.0)
    {
        return Err(StoreError::Invalid);
    }
    Ok(DetachedScreens { screens, frame, extra })
}
pub fn save(path: &Path, state: &DetachedScreens) -> Result<(), StoreError> {
    if state.screens.len() > MAX_DETACHED {
        return Err(StoreError::LimitExceeded);
    }
    let mut extra = state.extra.clone();
    extra.insert("schema".into(), 1.into());
    if let Some(frame) = &state.frame {
        extra.insert(
            "native_frame".into(),
            serde_json::to_value(frame).map_err(|_| StoreError::Invalid)?,
        );
    }
    let mut entries = Vec::new();
    for screen in &state.screens {
        let mut extra = screen.extra.clone();
        extra.insert("last_seen_ms".into(), screen.last_seen_ms.into());
        extra.insert(
            "placement_cbor".into(),
            base64::engine::general_purpose::STANDARD
                .encode(screen.placement.encode(v1::limits::CONFIG_STATE)?)
                .into(),
        );
        entries.push(serde_json::Value::Object(extra));
    }
    extra.insert("screens".into(), serde_json::Value::Array(entries));
    let bytes = serde_json::to_vec_pretty(&extra).map_err(|_| StoreError::Invalid)?;
    if bytes.len() > MAX_BYTES {
        return Err(StoreError::LimitExceeded);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    oink_foundation::storage::atomic_write(path, &bytes)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use oink_protocol::v1::{RawValue, schema::WireValue};
    #[test]
    fn wake_uses_a_validated_move_interrupted_by_path_loss_only_for_the_same_desktop() {
        use oink_display::arrangement::{NativeConfiguration, NativeDisplay, NativeOrigin};
        let main = NativeDisplay {
            key: "main".into(),
            primary: true,
            mode: "mode".into(),
            mirror_of: None,
            bounds: Rect::new(0., 0., 3840., 2160.),
        };
        let mut second = main.clone();
        second.key = "second".into();
        second.primary = false;
        second.bounds.x = 3840.;
        let mut current = NativeConfiguration {
            displays: vec![main, second],
        };
        let mut frame = NativeFrame {
            device: DeviceId([1; 32]),
            origin: Point::default(),
            scale: 1.,
            expected_origin: Point::default(),
            screens: current.sources().map(|d| (d.key.clone(), d.bounds)).collect(),
            missing: false,
            waiting_for_mode: false,
        };
        let edit = [
            NativeOrigin {
                key: "main".into(),
                origin: Point::default(),
            },
            NativeOrigin {
                key: "second".into(),
                origin: Point::new(3840., 1071.),
            },
        ];
        let expected = current.with_origins(&edit).unwrap();
        frame.interrupted_move(&edit, &[]);
        assert!(frame.wake_origins(&current).is_none(), "no path loss");
        frame.missing = true;
        assert_eq!(frame.wake_origins(&current).unwrap(), edit);
        assert!(frame.wake_origins(&expected).is_none(), "already restored");
        for change in ["replacement", "rotation", "resize", "mirror", "partial"] {
            let mut other = current.clone();
            match change {
                "replacement" => other.displays[1].key = "other".into(),
                "rotation" => other.displays[1].bounds = Rect::new(3840., 0., 2160., 3840.),
                "resize" => other.displays[0].bounds.w = 1920.,
                "mirror" => other.displays[1].mirror_of = Some("main".into()),
                _ => other.displays.truncate(1),
            }
            assert!(frame.wake_origins(&other).is_none(), "{change}");
        }
        current.displays[0].primary = false;
        current.displays[0].bounds.x = -3840.;
        current.displays[1].primary = true;
        current.displays[1].bounds.x = 0.;
        let staged = frame.wake_origins(&current).unwrap();
        assert_eq!(staged[0].origin, Point::new(-3840., -1071.));
        assert_eq!(staged[1].origin, Point::default());
    }

    fn screen(n: u32) -> dto::ScreenPlacement {
        let rect = RawValue::Map(
            [
                (1, 0.0f64.write()),
                (2, 0.0f64.write()),
                (3, 1.0f64.write()),
                (4, 1.0f64.write()),
            ]
            .into(),
        );
        dto::ScreenPlacement::from_raw(
            [
                (
                    1,
                    RawValue::Map(
                        [
                            (
                                1,
                                crate::config::store::wire_device(oink_foundation::DeviceId([1; 32])).write(),
                            ),
                            (2, RawValue::Text(n.to_string())),
                        ]
                        .into(),
                    ),
                ),
                (2, RawValue::Text("Display".into())),
                (3, rect.clone()),
                (4, rect),
                (5, 0u32.write()),
                (9, true.write()),
                (10, false.write()),
                (100, RawValue::Bytes(vec![3, 4])),
            ]
            .into(),
        )
        .unwrap()
    }
    #[test]
    fn bounded_memory_keeps_unknown_geometry_until_applied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DETACHED_FILE);
        let mut state = DetachedScreens::default();
        state.extra.insert("future".into(), true.into());
        for n in 0..10 {
            state.remember(screen(n), u64::from(n)).unwrap();
        }
        assert_eq!(state.screens.len(), 8);
        assert!(state.find(&screen(0).id().unwrap()).is_none());
        state.screens[0].extra.insert("future".into(), 1.into());
        save(&path, &state).unwrap();
        assert_eq!(load(&path).unwrap(), state);
        assert!(state.find(&screen(2).id().unwrap()).unwrap().raw().contains_key(&100));
        state.applied(&[screen(2).id().unwrap()]);
        assert!(state.find(&screen(2).id().unwrap()).is_none());
        assert!(state.find(&screen(3).id().unwrap()).is_some());
        std::fs::write(&path, b"{\"format\":1,\"screens\":[]}").unwrap();
        assert!(matches!(load(&path), Err(StoreError::Invalid)));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"format\":1,\"screens\":[]}");
        std::fs::write(&path, b"{\"schema\":2,\"screens\":[]}").unwrap();
        assert!(matches!(load_at_startup(&path), Err(StoreError::UnsupportedSchema)));
        assert_eq!(std::fs::read(&path).unwrap(), b"{\"schema\":2,\"screens\":[]}");
    }
    #[test]
    fn matching_uses_stable_identity_and_retains_identity_extensions() {
        let mut placement = screen(1).into_raw();
        let RawValue::Map(id) = placement.get_mut(&1).unwrap() else {
            unreachable!()
        };
        id.insert(99, true.write());
        let placement = dto::ScreenPlacement::from_raw(placement).unwrap();
        let plain = screen(1).id().unwrap();
        let mut state = DetachedScreens::default();
        state.remember(placement.clone(), 10).unwrap();
        assert_eq!(state.find(&plain), Some(&placement));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DETACHED_FILE);
        save(&path, &state).unwrap();
        let mut loaded = load(&path).unwrap();
        assert_eq!(loaded.find(&plain), Some(&placement));
        loaded.applied(&[plain]);
        assert!(loaded.screens.is_empty());
    }
}
