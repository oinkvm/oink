//! Durable option and volatile pause effects. The caller already authenticated
//! membership, capability and Boot; the owner gate covers CAS through publication.
use crate::{
    node::{Node, lock},
    threads::input::InputCommand,
};
use oink_protocol::v1::{
    Message, RawMap, dto,
    schema::{List, WireDto, WireValue},
};
use std::collections::BTreeMap;
type Failure = dto::ControlFailure;
fn field<T>(result: oink_protocol::v1::Result<T>) -> Result<T, Failure> {
    result.map_err(|_| Failure::InvalidValue)
}
fn current(item: &dto::DevicePreference) -> Result<dto::LocalOptionState, Failure> {
    dto::LocalOptionState::from_raw(
        [
            (1, field(item.option())?.write()),
            (2, field(item.value())?),
            (3, field(item.revision())?.write()),
        ]
        .into_iter()
        .collect(),
    )
    .map_err(|_| Failure::InvalidValue)
}

#[derive(Clone, Debug)]
struct GlobalVisibilityEdit {
    screen: Option<String>,
    hidden: bool,
}

/// Return the visibility changes represented by an old owner preference edit.
/// The owner preference remains the CAS input and response compatibility shell;
/// the actual visibility is committed to the shared layout register below.
fn screen_visibility_edits(
    before: &oink_protocol::v1::RawValue,
    after: &oink_protocol::v1::RawValue,
) -> Result<Vec<GlobalVisibilityEdit>, Failure> {
    let before = dto::ScreenPreferencesValue::read(before).map_err(|_| Failure::InvalidValue)?;
    let after = dto::ScreenPreferencesValue::read(after).map_err(|_| Failure::InvalidValue)?;
    let before_enabled = before
        .screens()
        .map_err(|_| Failure::InvalidValue)?
        .0
        .into_iter()
        .map(|screen| {
            Ok((
                screen.display().map_err(|_| Failure::InvalidValue)?.0,
                screen.enabled().map_err(|_| Failure::InvalidValue)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, Failure>>()?;
    let edits = after
        .screens()
        .map_err(|_| Failure::InvalidValue)?
        .0
        .into_iter()
        .filter_map(|screen| {
            let display = screen.display().ok()?.0;
            let enabled = screen.enabled().ok()?;
            (before_enabled.get(&display).copied() != Some(enabled)).then_some(GlobalVisibilityEdit {
                screen: Some(display),
                hidden: !enabled,
            })
        })
        .collect::<Vec<_>>();
    Ok(edits)
}

/// Build the owner-only remainder of a legacy ScreenPreferences edit. This
/// preserves gain and future fields while restoring enabled values to the old
/// baseline, so owner preferences can no longer become visibility authority.
fn without_screen_visibility(
    before: &oink_protocol::v1::RawValue,
    after: &oink_protocol::v1::RawValue,
) -> Result<oink_protocol::v1::RawValue, Failure> {
    let before = dto::ScreenPreferencesValue::read(before).map_err(|_| Failure::InvalidValue)?;
    let enabled = before
        .screens()
        .map_err(|_| Failure::InvalidValue)?
        .0
        .into_iter()
        .map(|screen| {
            Ok((
                screen.display().map_err(|_| Failure::InvalidValue)?.0,
                screen.enabled().map_err(|_| Failure::InvalidValue)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, Failure>>()?;
    let mut raw = after.as_map().map_err(|_| Failure::InvalidValue)?.clone();
    if let Some(oink_protocol::v1::RawValue::Array(screens)) = raw.get_mut(&1) {
        for screen in screens {
            let oink_protocol::v1::RawValue::Map(fields) = screen else {
                return Err(Failure::InvalidValue);
            };
            let display = match fields.get(&1) {
                Some(oink_protocol::v1::RawValue::Text(display)) => display.clone(),
                _ => return Err(Failure::InvalidValue),
            };
            fields.insert(3, enabled.get(&display).copied().unwrap_or(true).write());
        }
    }
    Ok(oink_protocol::v1::RawValue::Map(raw))
}
impl Node {
    pub(crate) fn edit_local_input_settings(
        &self,
        patch: &serde_json::Value,
        edit: impl FnOnce(&mut crate::config::Settings),
    ) -> crate::api::ApiResult<()> {
        // The API caller holds the owner gate across patch resolution and save.
        if lock(&self.inner.controls).safety_pending() {
            return Err(crate::api::ApiError::Unavailable {
                message: "Safety cleanup is pending".into(),
            });
        }
        let epoch = self.input_status()?.emergency_sequence;
        {
            let mut config = lock(&self.inner.config);
            let mut candidate = config.settings.clone();
            edit(&mut candidate);
            let preferences =
                config
                    .preview_preferences(&candidate)
                    .map_err(|error| crate::api::ApiError::InvalidArgument {
                        message: error.to_string(),
                    })?;
            self.preflight_owner_preferences(preferences)
                .map_err(|reason| crate::api::ApiError::InvalidArgument {
                    message: format!("{reason:?}"),
                })?;
            config
                .update_local(patch, |settings| *settings = candidate)
                .map_err(|error| crate::api::ApiError::InvalidState {
                    message: error.to_string(),
                })?;
        }
        #[cfg(target_os = "macos")]
        if patch.get("low_latency_network").is_some() {
            if let Some(links) = self.inner.links.get() {
                links
                    .network_priority()
                    .set_enabled(self.settings().low_latency_network);
            }
            // A standalone local switch must not reapply input transforms,
            // reset motion state or publish group preferences.
            if patch.as_object().is_some_and(|fields| fields.len() == 1) {
                self.emit(crate::api::ApiEvent::InputSettings(crate::agent_api::input_settings(
                    self,
                )));
                return Ok(());
            }
        }
        let apply = self.apply_saved_input_owner(epoch, false);
        let publish = self.publish_owner_preferences();
        self.apply_hotkeys(&self.effective_hotkeys());
        self.emit(crate::api::ApiEvent::InputSettings(crate::agent_api::input_settings(
            self,
        )));
        self.emit_group();
        apply
            .and(publish.map(|_| ()))
            .map_err(|reason| crate::api::ApiError::InvalidState {
                message: format!("Settings were saved; owner application failed: {reason:?}"),
            })
    }
    pub(crate) fn persist_input_safety_release(&self) {
        {
            // Keep the saved-state check and pending mark together. Otherwise an
            // ordinary pause can commit between them and a late release notice
            // can make its already completed receipt spuriously Busy again.
            let config = lock(&self.inner.config);
            if config.settings.routing.keyboard_mode != oink_foundation::input::InputMode::Disabled
                && config.settings.routing.mouse_mode != oink_foundation::input::InputMode::Disabled
            {
                return;
            }
            let mut state = lock(&self.inner.controls);
            if state.disable_safety_pending {
                return;
            }
            state.disable_safety_pending = true;
        }
        self.start_input_safety_release();
    }
    pub(crate) fn start_input_safety_release(&self) {
        let node = self.clone();
        self.inner.rt.spawn_blocking(move || {
            let _gate = node.owner_gate();
            let saved = lock(&node.inner.config).update_owner(|owner| owner.release_input_disables());
            let published = node.publish_owner_preferences();
            if saved.is_ok() {
                lock(&node.inner.controls).disable_safety_pending = false;
            }
            if saved.is_err() || published.is_err() {
                tracing::warn!("input disable release persistence/publication failed");
            }
            node.emit(crate::api::ApiEvent::Pause(node.pause_status()));
            node.refresh_device_cards();
        });
    }
    pub(crate) fn seed_live_screen_preferences(
        &self,
        displays: &[oink_foundation::display::DisplayInfo],
    ) -> Result<(), Failure> {
        let _gate = self.owner_gate();
        let changed = {
            let mut config = lock(&self.inner.config);
            let upserts: Vec<_> = displays
                .iter()
                .filter(|display| {
                    !config
                        .settings
                        .screen_preferences
                        .screens
                        .iter()
                        .any(|screen| screen.display == display.key)
                })
                .map(|display| {
                    oink_protocol::v1::RawValue::Map(
                        [
                            (1, oink_protocol::v1::RawValue::Text(display.key.clone())),
                            (2, 1f64.write()),
                            // A virtual screen is still visible until the user hides it.
                            (3, true.write()),
                        ]
                        .into(),
                    )
                })
                .collect();
            if upserts.is_empty() {
                false
            } else {
                let patch = oink_protocol::v1::RawValue::Map(
                    [(
                        1,
                        oink_protocol::v1::RawValue::Map([(1, oink_protocol::v1::RawValue::Array(upserts))].into()),
                    )]
                    .into(),
                );
                let revision = config
                    .owner()
                    .revision(dto::LocalOption::ScreenPreferences)
                    .ok_or(Failure::UnsupportedOption)?;
                let mut candidate = config.owner().clone();
                candidate.edit(dto::LocalOption::ScreenPreferences, revision, patch.clone())?;
                self.preflight_owner_preferences(candidate.preferences())?;
                config.edit_owner(dto::LocalOption::ScreenPreferences, revision, patch)?;
                true
            }
        };
        if changed {
            self.publish_owner_preferences()?;
        }
        Ok(())
    }
    pub(crate) fn preflight_owner_preferences(&self, preferences: Vec<dto::DevicePreference>) -> Result<(), Failure> {
        let config = self.link_config().map_err(|_| Failure::Offline)?;
        let mut facts = (*config.local_facts()).clone();
        // Name is both a durable option and a top-level display hint. Account
        // for both copies before the atomic settings transaction can commit.
        let name = preferences
            .iter()
            .find(|item| item.option() == Ok(dto::LocalOption::DeviceName))
            .and_then(|item| item.value().ok());
        facts
            .edit(|raw| {
                raw.insert(18, List::<dto::DevicePreference, 32>(preferences).write());
                if let Some(name) = name {
                    raw.insert(6, name);
                }
            })
            .map_err(|_| Failure::InvalidValue)?;
        facts.encode(128 * 1024).map_err(|_| Failure::InvalidValue)?;
        Ok(())
    }
    pub(crate) fn publish_owner_preferences(&self) -> Result<u64, Failure> {
        let preferences = lock(&self.inner.config).owner().preferences();
        let pause = lock(&self.inner.controls).pause.state();
        self.link_config()
            .map_err(|_| Failure::Offline)?
            .publish_local_owner(preferences, pause)
            .map_err(|_| Failure::ApplyFailed)
    }
    fn apply_saved_input_owner(
        &self,
        expected_emergency_sequence: u64,
        explicit_game_selection: bool,
    ) -> Result<(), Failure> {
        let settings = self.settings();
        let input = self.input_thread().map_err(|_| Failure::ApplyFailed)?;
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        input.send(InputCommand::ApplyOwnerPreferences {
            explicit_game_selection,
            routing: settings.routing.clone(),
            accept_contacts: settings.accept_contacts,
            input_transform: settings.input_transform.clone(),
            expected_emergency_sequence,
            reply,
        });
        let applied = result
            .recv_timeout(std::time::Duration::from_secs(3))
            .map_err(|_| Failure::ApplyFailed)??;
        if applied.cleanup_pending {
            return Err(Failure::ApplyFailed);
        }
        if let Some(clip) = self.clipboard() {
            clip.set_enabled(settings.clipboard_enabled);
        }
        self.publish_local_options();
        Ok(())
    }
    pub(crate) fn apply_option_request(
        &self,
        requester: super::transactions::Requester,
        group: oink_foundation::GroupId,
        request: dto::SetLocalOption,
    ) -> Result<Message, Failure> {
        let option = field(request.option())?;
        let expected = field(request.expected_revision())?;
        let patch = field(request.value())?;
        // Frozen v1 KeyboardMode only accepts Shared/Local. Disable arrives as
        // option 5 and is translated by the local owner into mode Disabled.
        if option == dto::LocalOption::KeyboardMode && patch.as_u64().map_err(|_| Failure::InvalidValue)? > 1 {
            return Err(Failure::InvalidValue);
        }
        if matches!(
            option,
            dto::LocalOption::AcceptContacts | dto::LocalOption::TouchpadInjection
        ) && bool::read(&patch).map_err(|_| Failure::InvalidValue)?
            && !self.contacts_injection_available()
        {
            return Err(Failure::UnsupportedOption);
        }
        let (item, outcome, reason, sequence, persisted) = if matches!(
            option,
            dto::LocalOption::ForwardingEnabled
                | dto::LocalOption::ForwardingControls
                | dto::LocalOption::AudioExitClaim
                | dto::LocalOption::MicrophoneShareClaim
                | dto::LocalOption::MicrophoneControls
                | dto::LocalOption::MicrophoneReceiveMuted
                | dto::LocalOption::MicrophoneInput
        ) {
            let audio = self.inner.audio.get().ok_or(Failure::Offline)?;
            let item = if option == dto::LocalOption::AudioExitClaim {
                let value = bool::read(&patch).map_err(|_| Failure::InvalidValue)?;
                self.inner
                    .rt
                    .block_on(audio.set_claim(super::runtime::boot(requester), group, value, expected))?
            } else if field(request.defer_persistence())? {
                self.inner.rt.block_on(audio.set_option_with_persistence(
                    super::runtime::boot(requester),
                    group,
                    option,
                    expected,
                    patch,
                    true,
                ))?
            } else {
                self.inner.rt.block_on(audio.set_option(
                    super::runtime::boot(requester),
                    group,
                    option,
                    expected,
                    patch,
                ))?
            };
            (
                item.current,
                item.outcome,
                item.reason,
                item.fact_sequence,
                item.persisted,
            )
        } else {
            #[cfg(windows)]
            let _observation = if matches!(
                option,
                dto::LocalOption::SyncSystemArrangement | dto::LocalOption::DisableHiddenDisplays
            ) {
                let guard = lock(&self.inner.profiles.native.observation_gate);
                let _ = self.follow_windows_reconnections().map_err(|_| Failure::ApplyFailed)?;
                Some(guard)
            } else {
                None
            };
            let _gate = self.owner_gate();
            self.owner_authority(requester, group, &Message::ConfigSetLocalOption(request.clone()))?;
            let emergency_sequence = self
                .input_status()
                .map_err(|_| Failure::ApplyFailed)?
                .emergency_sequence;
            let (mut item, owner_patch, persist_owner, global_edits) = {
                let config = lock(&self.inner.config);
                let mut candidate = config.owner().clone();
                candidate.edit(option, expected, patch.clone())?;
                if option == dto::LocalOption::ScreenShared {
                    (
                        config.owner().item(option).ok_or(Failure::UnsupportedOption)?,
                        patch.clone(),
                        false,
                        vec![GlobalVisibilityEdit {
                            screen: None,
                            hidden: !bool::read(&patch).map_err(|_| Failure::InvalidValue)?,
                        }],
                    )
                } else if option == dto::LocalOption::ScreenPreferences {
                    let before = config.owner().value(option).ok_or(Failure::UnsupportedOption)?;
                    let after = candidate.value(option).ok_or(Failure::UnsupportedOption)?;
                    let global_edits = screen_visibility_edits(&before, &after)?;
                    if global_edits.is_empty() {
                        (
                            candidate.item(option).ok_or(Failure::UnsupportedOption)?,
                            patch.clone(),
                            true,
                            global_edits,
                        )
                    } else {
                        let owner_value = without_screen_visibility(&before, &after)?;
                        let owner_patch = crate::config::owner::typed_patch(option, &before, &owner_value);
                        let mut owner_candidate = config.owner().clone();
                        let persist_owner = !owner_patch.as_map().map_err(|_| Failure::InvalidValue)?.is_empty();
                        let item = if persist_owner {
                            owner_candidate.edit(option, expected, owner_patch.clone())?
                        } else {
                            owner_candidate.item(option).ok_or(Failure::UnsupportedOption)?
                        };
                        (item, owner_patch, persist_owner, global_edits)
                    }
                } else {
                    (
                        candidate.item(option).ok_or(Failure::UnsupportedOption)?,
                        patch.clone(),
                        true,
                        Vec::new(),
                    )
                }
            };
            let owner_preferences = if persist_owner {
                let mut candidate = lock(&self.inner.config).owner().clone();
                candidate.edit(option, expected, owner_patch.clone())?;
                candidate.preferences()
            } else {
                lock(&self.inner.config).owner().preferences()
            };
            self.preflight_owner_preferences(owner_preferences)?;
            #[cfg(windows)]
            if matches!(
                option,
                dto::LocalOption::SyncSystemArrangement | dto::LocalOption::DisableHiddenDisplays
            ) && !bool::read(&patch).map_err(|_| Failure::InvalidValue)?
                && let Some(backend) = &self.inner.display_backend
            {
                backend.release_disabled_displays().map_err(|_| Failure::ApplyFailed)?;
                self.link_config()
                    .map_err(|_| Failure::Offline)?
                    .initialize_displays(backend.displays().map_err(|_| Failure::ApplyFailed)?)
                    .map_err(|_| Failure::ApplyFailed)?;
            }
            if persist_owner {
                item = lock(&self.inner.config).edit_owner(option, expected, owner_patch)?;
            }
            // Switching the policy on applies the current shared layout's hidden
            // screens once, through the same writer an accepted layout uses. The
            // policy is already stored, so that writer reads it as enabled; the
            // backend keeps the last active screen. Switching off released above.
            #[cfg(windows)]
            let policy_apply = if option == dto::LocalOption::DisableHiddenDisplays
                && bool::read(&patch).map_err(|_| Failure::InvalidValue)?
            {
                let layout = self
                    .link_config()
                    .map_err(|_| Failure::Offline)?
                    .applied()
                    .layout
                    .clone();
                self.apply_global_layout_visibility(&layout)
                    .map_err(|_| Failure::ApplyFailed)
            } else {
                Ok(())
            };
            #[cfg(not(windows))]
            let policy_apply: Result<(), Failure> = Ok(());
            let global_apply = global_edits.into_iter().try_for_each(|edit| {
                self.edit_global_visibility(self.id().into(), edit.screen.as_deref(), edit.hidden)
                    .map_err(|_| Failure::ApplyFailed)
            });
            // Both Shared and Disabled leave the screen's Locked menu mode.
            // The command already reached the screen owner; release that owner's
            // pin even when the durable preference is unchanged. The input fence
            // publishes the unlock tombstone before the typed owner receipt.
            let released = if option == dto::LocalOption::ScreenShared {
                self.input_thread().map_err(|_| Failure::ApplyFailed).and_then(|input| {
                    let (reply, result) = std::sync::mpsc::sync_channel(1);
                    input.send(InputCommand::ReleaseOwnedFocusLock { reply });
                    let applied = result
                        .recv_timeout(std::time::Duration::from_secs(3))
                        .map_err(|_| Failure::ApplyFailed)??;
                    if applied.cleanup_pending {
                        Err(Failure::ApplyFailed)
                    } else {
                        Ok(())
                    }
                })
            } else {
                Ok(())
            };
            let owner_changed = field(item.revision())? != expected;
            let applied = released.and(policy_apply).and(global_apply).and_then(|()| {
                // A shortcut changes this device's runtime mode without changing option 18.
                // Fence even a same-value selection before returning the durable NoChange.
                let explicit_game_selection = option == dto::LocalOption::GameModePreference;
                if owner_changed || explicit_game_selection {
                    self.apply_saved_input_owner(emergency_sequence, explicit_game_selection)
                } else {
                    Ok(())
                }
            });
            let publication = self.publish_owner_preferences();
            let failure = applied.err().or_else(|| publication.as_ref().err().copied());
            let outcome = if failure.is_some() {
                dto::ControlOutcome::Failed
            } else if field(item.revision())? == expected {
                dto::ControlOutcome::NoChange
            } else {
                dto::ControlOutcome::Applied
            };
            (item, outcome, failure.unwrap_or(Failure::None), publication.ok(), true)
        };
        let target = super::requests::wire_boot(crate::device_cards::OwnerVersion {
            group: oink_foundation::GroupId([0; 16]).into(),
            device: self.id().into(),
            boot_nonce: self.inner.boot.nonce,
            revision: 1,
        });
        let raw: RawMap = [
            (1, field(request.request_id())?.write()),
            (2, target.write()),
            (3, outcome.write()),
            (4, reason.write()),
            (5, current(&item)?.write()),
            (6, sequence.write()),
            (7, persisted.write()),
        ]
        .into_iter()
        .collect();
        dto::LocalEditResult::from_raw(raw)
            .map(Message::ConfigLocalEditResult)
            .map_err(|_| Failure::InvalidValue)
    }
    pub(crate) fn apply_pause_request(
        &self,
        requester: super::transactions::Requester,
        group: oink_foundation::GroupId,
        request: dto::PauseDevice,
    ) -> Result<Message, Failure> {
        let _gate = self.owner_gate();
        self.owner_authority(requester, group, &Message::ConfigPauseDevice(request.clone()))?;
        let remote = requester.device.0 != self.id();
        let paused = field(request.paused())?;
        if !paused && self.remote_desktop() {
            return Err(Failure::StateConflict);
        }
        self.consume_local_emergency();
        let observed = self.input_status().map_err(|_| Failure::ApplyFailed)?;
        let mut candidate = lock(&self.inner.controls).pause.clone();
        let previous = candidate.revision();
        let outcome = candidate.command(field(request.expected_revision())?, paused, remote)?;
        let input = self.input_thread().map_err(|_| Failure::ApplyFailed)?;
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        input.send(InputCommand::ApplyOwnerPause {
            paused,
            expected_emergency_sequence: observed.emergency_sequence,
            reply,
        });
        let applied = result
            .recv_timeout(std::time::Duration::from_secs(3))
            .map_err(|_| Failure::OutcomeUnknown)??;
        self.consume_local_emergency();
        {
            let mut state = lock(&self.inner.controls);
            if state.pause.revision() != previous
                || (!paused && applied.emergency_sequence != observed.emergency_sequence)
            {
                return Err(Failure::StaleRevision);
            }
            state.pause = candidate;
        }
        // A pause's own release advances the native safety fence. Commit both
        // preferences under this same owner gate before publishing its receipt;
        // resumes still reject any intervening safety sequence above.
        let release_failure = if paused {
            let saved = lock(&self.inner.config).update_owner(|owner| owner.release_input_disables());
            lock(&self.inner.controls).disable_safety_pending = saved.is_err();
            saved.err().map(|_| Failure::PersistenceFailed)
        } else {
            None
        };
        if let Some(clip) = self.clipboard() {
            clip.set_paused(paused);
        }
        if let Some(diagnostics) = self.inner.diagnostics.get() {
            diagnostics.recorder.set_suspended(paused);
        }
        let publication = self.publish_owner_preferences();
        let failure = if applied.cleanup_pending {
            Some(Failure::ApplyFailed)
        } else {
            None
        }
        .or(release_failure)
        .or_else(|| publication.as_ref().err().copied());
        let raw: RawMap = [
            (1, field(request.request_id())?.write()),
            (2, field(request.target())?.write()),
            (
                3,
                if failure.is_some() {
                    dto::ControlOutcome::Failed
                } else {
                    outcome
                }
                .write(),
            ),
            (4, failure.unwrap_or(Failure::None).write()),
            (5, lock(&self.inner.controls).pause.state().write()),
            (6, publication.ok().write()),
        ]
        .into_iter()
        .collect();
        dto::PauseDeviceResult::from_raw(raw)
            .map(Message::ConfigPauseDeviceResult)
            .map_err(|_| Failure::InvalidValue)
    }
}
