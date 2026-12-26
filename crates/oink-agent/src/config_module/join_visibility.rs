//! v1 pairing appends geometry only. The exact signed result cannot change
//! (0.3.7 recomputes it). Stage the arriving groups' visibility and corner
//! blocks in the local envelope alongside that result, then author one ordinary layout edit after
//! projection. Never copy a saved profile or overwrite an existing target.
use super::group_store::StoredGroupState;
use crate::config::store::StoreError;
use oink_foundation::DeviceId;
use oink_network::wire_identity::read_device;
use oink_protocol::v1::{
    self, RawMap, RawValue, dto,
    schema::{WireDto, WireValue},
};
use std::collections::BTreeMap;

const PENDING: &str = "joining_visibility";

#[derive(serde::Serialize, serde::Deserialize)]
struct Visibility {
    device: DeviceId,
    hidden: Option<bool>,
    screens: BTreeMap<String, bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    corner_block: Option<u32>,
}

fn capture(source: &dto::Register, devices: &[DeviceId]) -> v1::Result<Vec<Visibility>> {
    let mut result = Vec::new();
    for group in v1::layout::register_value(source)?.devices()?.0 {
        let device = read_device(&group.device()?)?;
        if !devices.contains(&device) {
            continue;
        }
        let hidden = group.raw().contains_key(&5).then(|| group.hidden()).transpose()?;
        let mut screens = BTreeMap::new();
        for screen in group.screens()?.0 {
            if screen.raw().contains_key(&11) {
                screens.insert(screen.id()?.display()?.0, screen.hidden()?);
            }
        }
        let corner_block = Some(group.corner_block()?).filter(|percent| *percent > 0);
        if hidden.is_some() || !screens.is_empty() || corner_block.is_some() {
            result.push(Visibility {
                device,
                hidden,
                screens,
                corner_block,
            });
        }
    }
    Ok(result)
}

fn apply(raw: &mut RawMap, saved: &[Visibility]) -> v1::Result<()> {
    let mut groups = dto::LayoutValue::from_raw(raw.clone())?.devices()?.0;
    for group in &mut groups {
        let device = read_device(&group.device()?)?;
        let Some(previous) = saved.iter().find(|entry| entry.device == device) else {
            continue;
        };
        let mut fields = group.raw().clone();
        if let Some(hidden) = previous.hidden {
            fields.entry(5).or_insert_with(|| hidden.write());
        }
        if let Some(percent) = previous.corner_block {
            fields.entry(6).or_insert_with(|| percent.write());
        }
        let mut screens = Vec::new();
        for screen in group.screens()?.0 {
            let key = screen.id()?.display()?.0;
            let mut item = screen.into_raw();
            if let Some(hidden) = previous.screens.get(&key) {
                item.entry(11).or_insert_with(|| hidden.write());
            }
            screens.push(RawValue::Map(item));
        }
        fields.insert(4, RawValue::Array(screens));
        *group = dto::DevicePlacement::from_raw(fields)?;
    }
    raw.insert(1, RawValue::Array(groups.iter().map(WireValue::write).collect()));
    Ok(())
}

impl StoredGroupState {
    pub(super) fn stage_join_visibility(&mut self, plan: &dto::MergePlan) -> Result<(), StoreError> {
        let arriving = plan
            .geometry_patch()?
            .appended_devices()?
            .0
            .into_iter()
            .map(|g| read_device(&g.device()?))
            .collect::<v1::Result<Vec<_>>>()?;
        let saved = capture(&self.layout_register()?, &arriving)?;
        if !saved.is_empty() {
            self.envelope[PENDING] = serde_json::to_value(saved).map_err(|_| StoreError::Invalid)?;
        }
        Ok(())
    }

    pub(super) fn has_join_visibility(&self) -> bool {
        self.envelope.get(PENDING).is_some()
    }

    pub(super) fn finish_join_visibility(&mut self) -> Result<(), StoreError> {
        let value = self.envelope.get(PENDING).ok_or(StoreError::Invalid)?;
        let saved: Vec<Visibility> = serde_json::from_value(value.clone()).map_err(|_| StoreError::Invalid)?;
        self.edit_layout(&self.layout_register()?.version()?, |raw| apply(raw, &saved))?;
        self.envelope
            .as_object_mut()
            .ok_or(StoreError::Invalid)?
            .remove(PENDING);
        Ok(())
    }

    /// Leaving or being removed starts a singleton with no foreign geometry.
    /// Keep only our own screens, with the new group's default origin.
    pub(super) fn restart_alone(&mut self, fresh: dto::GroupState) -> Result<(), StoreError> {
        let old = v1::layout::register_value(&self.layout_register()?)?;
        self.state = fresh;
        for group in old.devices()?.0 {
            if read_device(&group.device()?)? == self.device {
                let mut fields = group.into_raw();
                fields.insert(2, RawValue::Map([(1, 0.0_f64.write()), (2, 0.0_f64.write())].into()));
                self.edit_layout(&self.layout_register()?.version()?, |raw| {
                    raw.insert(1, RawValue::Array(vec![RawValue::Map(fields)]));
                    Ok(())
                })?;
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_module::{group_store, layout_wire};
    use oink_display::layout::Layout;
    use oink_network::{group_state::State, identity::Identity};

    #[test]
    fn staged_visibility_survives_restart_without_changing_signed_geometry() {
        let identity = Identity::from_seed([8; 32]);
        let device = identity.id();
        let offline = DeviceId([3; 32]);
        let target = DeviceId([4; 32]);
        let state = State::create(&identity, "test", "test", 1).unwrap();
        let mut stored = StoredGroupState::new(device, state.wire().clone()).unwrap();
        let display = oink_display::DisplayInfo {
            key: "same-key".into(),
            name: "monitor".into(),
            bounds: oink_foundation::Rect::new(0., 0., 800., 600.),
            pixel_width: 800,
            pixel_height: 600,
            reference_extent: None,
            rotation_deg: 0,
            is_primary: true,
            is_builtin: false,
            is_virtual: false,
        };
        let layout = Layout::auto(&[
            (device, vec![display.clone()]),
            (offline, vec![display.clone()]),
            (target, vec![display]),
        ]);
        let value = layout_wire::to_wire(&layout, dto::LayoutSource::Manual).unwrap();
        stored
            .edit_layout(&stored.layout_register().unwrap().version().unwrap(), |raw| {
                *raw = value.into_raw();
                Ok(())
            })
            .unwrap();
        let original = stored.layout_register().unwrap();
        let mut source = layout;
        for placement in &mut source.screens {
            placement.screen_visibility_known = true;
            placement.screen_hidden = placement.id.device != offline;
            placement.device_visibility_known = true;
            placement.device_hidden = placement.id.device == offline;
        }
        source.set_corner_block(device, 45);
        let source = v1::layout::edit_register(
            &original,
            &original.version().unwrap(),
            oink_network::wire_identity::device(device),
            |raw| {
                *raw = layout_wire::to_wire(&source, dto::LayoutSource::Manual)?.into_raw();
                Ok(())
            },
        )
        .unwrap();
        let saved = capture(&source, &[device, offline]).unwrap();
        stored.envelope[PENDING] = serde_json::to_value(saved).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(group_store::STATE_FILE);
        group_store::save(&file, &stored).unwrap();
        let mut recovered = group_store::load(&file, device).unwrap().unwrap();
        assert_eq!(recovered.layout_register().unwrap(), original);
        recovered.finish_join_visibility().unwrap();
        assert!(!recovered.has_join_visibility());
        let register = recovered.layout_register().unwrap();
        assert_eq!(register.value().unwrap(), original.value().unwrap());
        let result = layout_wire::from_register(&register).unwrap();
        assert_eq!(result.corner_block(device), 45);
        assert_eq!(result.corner_block(offline), 0);
        for s in result.screens {
            assert_eq!(s.screen_hidden, s.id.device == device);
            assert_eq!(s.screen_visibility_known, s.id.device != target);
            assert_eq!(s.device_hidden, s.id.device == offline);
        }
    }
}
