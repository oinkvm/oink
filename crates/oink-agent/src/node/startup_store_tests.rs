use super::*;
use oink_protocol::v1::dto::LocalOption;
use oink_test_support::input::FakeInput;

fn options(data_dir: &std::path::Path) -> NodeOptions {
    NodeOptions {
        net: oink_test_support::network_config(data_dir.to_path_buf(), "synthetic", 0),
        input: Arc::new(FakeInput::new()),
        displays: Vec::new(),
        display_backend: None,
        clipboard: None,
        mode_switch_in_callback: true,
        capture_reports_key_repeat: false,
        cursor_trail: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn backend_rebuilds_missing_and_damaged_user_stores() {
    let home = tempfile::tempdir().unwrap();
    let files = [
        "settings.json",
        "presence.cbor",
        "addresses.json",
        "metadata-cache.cbor",
        "detached-screens.json",
    ];
    let start = || Node::start_with_fake_platform(options(home.path()));
    let node = start().await.unwrap();
    node.shutdown().await;
    for file in files {
        let path = home.path().join(file);
        let valid = std::fs::read(&path).unwrap();
        for damaged in [&b""[..], &valid[..valid.len() / 2], b"!!"] {
            std::fs::write(&path, damaged).unwrap();
            let node = start().await.unwrap_or_else(|e| panic!("{file}: {e:#}"));
            node.shutdown().await;
            assert_eq!(std::fs::read(&path).unwrap(), valid, "{file}");
            let prefix = format!("{file}.invalid-");
            let backups: Vec<_> = std::fs::read_dir(home.path())
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_str().unwrap().starts_with(&prefix))
                .collect();
            assert_eq!(backups.len(), 1, "{file}");
            assert_eq!(std::fs::read(backups[0].path()).unwrap(), damaged, "{file}");
        }
    }
}

#[tokio::test]
async fn new_boot_restores_disabled_sources_to_shared_and_preserves_enabled_modes() {
    use oink_foundation::input::InputMode;
    use oink_protocol::v1::schema::WireValue;

    for keyboard in [InputMode::Disabled, InputMode::Local, InputMode::Shared] {
        for mouse in [InputMode::Disabled, InputMode::Local, InputMode::Shared] {
            let home = tempfile::tempdir().unwrap();
            let mut config = AgentConfig::load_from(home.path()).unwrap();
            config
                .update(|settings| {
                    settings.routing.keyboard_mode = keyboard;
                    settings.routing.mouse_mode = mouse;
                })
                .unwrap();
            let revisions = [LocalOption::KeyboardMode, LocalOption::MouseMode]
                .map(|option| config.owner().revision(option).unwrap());
            let mut previous_boot = None;
            for _ in 0..2 {
                let node = Node::prepare(options(home.path())).unwrap();
                assert_ne!(Some(node.inner.boot.nonce), previous_boot);
                previous_boot = Some(node.inner.boot.nonce);
                for config in [
                    lock(&node.inner.config).clone(),
                    AgentConfig::load_from(home.path()).unwrap(),
                ] {
                    for (option, before, actual, revision) in [
                        (
                            LocalOption::KeyboardMode,
                            keyboard,
                            config.settings.routing.keyboard_mode,
                            revisions[0],
                        ),
                        (
                            LocalOption::MouseMode,
                            mouse,
                            config.settings.routing.mouse_mode,
                            revisions[1],
                        ),
                    ] {
                        let expected = if before == InputMode::Disabled {
                            InputMode::Shared
                        } else {
                            before
                        };
                        assert_eq!(actual, expected);
                        assert_eq!(
                            config.owner().value(option),
                            Some((if expected == InputMode::Shared { 0u32 } else { 1u32 }).write())
                        );
                        assert_eq!(
                            config.owner().revision(option),
                            Some(revision + u64::from(before == InputMode::Disabled))
                        );
                    }
                    assert_eq!(config.owner().value(LocalOption::KeyboardDisabled), Some(false.write()));
                }
                assert!(node.inner.input.get().is_none());
                assert!(node.inner.links.get().is_none());
                assert!(node.inner.group.get().is_none());
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persisted_disables_never_enter_started_input_or_published_owner_facts() {
    use oink_foundation::input::InputMode;
    use oink_protocol::v1::schema::WireValue;
    for mouse in [InputMode::Disabled, InputMode::Local] {
        let home = tempfile::tempdir().unwrap();
        let mut config = AgentConfig::load_from(home.path()).unwrap();
        config
            .update(|settings| {
                settings.routing.keyboard_mode = InputMode::Disabled;
                settings.routing.mouse_mode = mouse;
            })
            .unwrap();
        let node = Node::start_with_fake_platform(options(home.path())).await.unwrap();
        let expected = if mouse == InputMode::Disabled {
            InputMode::Shared
        } else {
            InputMode::Local
        };
        assert!(!node.input_status().unwrap().keyboard_disabled);
        assert_eq!(node.input_status().unwrap().keyboard_mode, InputMode::Shared);
        assert_eq!(node.input_status().unwrap().mouse_mode, expected);
        let preferences = node
            .link_config()
            .unwrap()
            .local_facts()
            .preferences()
            .unwrap()
            .unwrap()
            .0;
        assert_eq!(
            preferences
                .iter()
                .find(|p| p.option() == Ok(LocalOption::KeyboardDisabled))
                .unwrap()
                .value()
                .unwrap(),
            false.write()
        );
        assert_eq!(
            preferences
                .iter()
                .find(|p| p.option() == Ok(LocalOption::KeyboardMode))
                .unwrap()
                .value()
                .unwrap(),
            0u32.write()
        );
        assert_eq!(
            preferences
                .iter()
                .find(|p| p.option() == Ok(LocalOption::MouseMode))
                .unwrap()
                .value()
                .unwrap(),
            (if expected == InputMode::Shared { 0u32 } else { 1u32 }).write()
        );
        node.shutdown().await;
    }
}

#[test]
fn diagnostics_storage_never_blocks_sharing_or_ipc() {
    use crate::{api::AgentApi, host::AgentHost, remote::RemoteApi};
    use std::fs;

    for (relative, repairable, configured) in [
        ("Logs", false, true),
        ("Logs/Diagnostics", true, true),
        ("Logs/Diagnostics/buffer", true, true),
        ("Logs/Diagnostics/domain", false, true),
        ("Logs/Diagnostics/domain", false, false),
        ("Logs/Diagnostics/running", false, true),
    ] {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        let path = dir.join(relative);
        let parent = path.parent().unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        fs::create_dir_all(parent).unwrap();
        let previous = parent.join(format!("{name}.invalid-1"));
        if relative == "Logs" {
            fs::write(&path, b"not a directory").unwrap();
        } else if repairable {
            fs::write(&path, b"original\0bytes").unwrap();
            fs::write(&previous, b"previous").unwrap();
        } else {
            fs::create_dir(&path).unwrap();
        }
        AgentConfig::load_from(dir)
            .unwrap()
            .update(|s| s.diagnostics_enabled = configured)
            .unwrap();
        let host = AgentHost::start_with_fake_platform(options(dir), true).unwrap();
        assert!(host.node().links().is_ok());
        assert!(host.node().input_thread().is_ok());
        let remote = RemoteApi::new(dir);
        let overview = remote.overview().unwrap();
        assert_eq!(overview.this_device.id.0, host.node().id());
        assert!(overview.sharing_enabled && overview.group.is_some());
        let status = remote.diagnostics_status().unwrap();
        assert_eq!(status.configured_enabled, configured);
        assert_eq!(status.enabled, repairable);
        if repairable {
            assert!(status.unavailable.is_none());
            host.node().inner.diagnostics.get().unwrap().recorder.wait_recovery();
            assert!(path.is_dir());
            assert_eq!(fs::read(&previous).unwrap(), b"previous");
            let prefix = format!("{name}.invalid-");
            let backups: Vec<_> = fs::read_dir(parent)
                .unwrap()
                .flatten()
                .filter(|entry| entry.path() != previous && entry.file_name().to_string_lossy().starts_with(&prefix))
                .collect();
            assert_eq!(backups.len(), 1);
            assert_eq!(fs::read(backups[0].path()).unwrap(), b"original\0bytes");
            remote.set_diagnostics_enabled(false).unwrap();
            assert!(!remote.diagnostics_status().unwrap().enabled);
            remote.set_diagnostics_enabled(true).unwrap();
            assert!(remote.diagnostics_status().unwrap().enabled);
        } else {
            let issue = status.unavailable.unwrap();
            if relative == "Logs" {
                assert!(matches!(issue.location.as_str(), "Logs" | "Logs/Diagnostics"));
            } else {
                assert_eq!(issue.location, relative);
            }
            assert!(issue.code.is_some());
            assert!(remote.export_diagnostics_range(Some(30)).is_err());
            assert!(remote.diagnostics_folder().is_err());
            assert!(remote.set_diagnostics_enabled(!configured).is_err());
            assert_eq!(remote.diagnostics_status().unwrap().configured_enabled, configured);
        }
        assert!(remote.overview().is_ok());
        drop(remote);
        host.shutdown_and_wait();
    }
}

fn assert_settings_after_identity_change(
    before: &[u8],
    after: &[u8],
    group: oink_foundation::GroupId,
    device: DeviceId,
) {
    use crate::config::{owner::MAX_OWNER_BYTES, store};
    use base64::Engine;
    use oink_protocol::v1::{RawMap, RawValue, cbor, schema::WireValue};

    let split = |bytes: &[u8]| {
        let mut settings: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let encoded = settings.as_object_mut().unwrap().remove("device_options_cbor").unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(encoded.as_str().unwrap())
            .unwrap();
        (settings, cbor::decode_map(&bytes, MAX_OWNER_BYTES).unwrap())
    };
    let (local, mut expected) = split(before);
    let (actual_local, actual) = split(after);
    assert_eq!(actual_local, local);

    // Compare the stored options, including fields omitted by the peer-facing
    // projection. Entering a new group advances both null roles exactly once.
    let RawValue::Array(items) = expected.get_mut(&2).unwrap() else {
        panic!("missing preferences")
    };
    let mut advance = |option: LocalOption| {
        let item = items
            .iter_mut()
            .find(|item| item.as_map().unwrap()[&1] == option.write())
            .unwrap();
        let RawValue::Map(fields) = item else { unreachable!() };
        assert_eq!(fields[&3], RawValue::Null);
        let revision = fields[&2].as_u64().unwrap().checked_add(1).unwrap();
        fields.insert(2, revision.write());
        revision
    };
    let speaker = advance(LocalOption::AudioExitClaim);
    let microphone = advance(LocalOption::MicrophoneShareClaim);
    let actual_items = store::entries(&actual).unwrap();
    assert_eq!(actual_items.len(), items.len());
    for (actual_item, expected_item) in actual_items.iter().zip(items.iter()) {
        let option = LocalOption::read(&expected_item.as_map().unwrap()[&1]).unwrap();
        assert_eq!(actual_item, expected_item, "stored option {option:?}");
    }

    // Keep all previous group history. Only append the new device's two
    // empty claim records and select the actual new single-device group.
    let group_id = RawValue::Bytes(group.0.to_vec());
    assert_ne!(expected[&4], group_id);
    let claims = |revision: u64| -> RawMap {
        let record = RawValue::Map(
            [
                (1, store::wire_device(device).write()),
                (2, revision.write()),
                (3, RawValue::Null),
            ]
            .into(),
        );
        [
            (1, group_id.clone()),
            (2, 0u64.write()),
            (3, RawValue::Array(vec![record])),
            (4, RawValue::Null),
        ]
        .into()
    };
    let mut history = claims(speaker);
    history.insert(5, RawValue::Map(claims(microphone)));
    let RawValue::Array(groups) = expected.get_mut(&3).unwrap() else {
        panic!("missing group history")
    };
    groups.push(RawValue::Map(history));
    expected.insert(4, group_id);
    assert_eq!(actual, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_key_keeps_old_group_blocked_but_readable_corruption_allows_a_clean_start() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path();
    let start = || Node::start_with_fake_platform(options(root));
    let first = start().await.unwrap();
    let original = first.id();
    first.shutdown().await;
    let group = root.join("group-state.json");
    let settings = root.join("settings.json");
    let old_group = std::fs::read(&group).unwrap();
    let preferences = std::fs::read(&settings).unwrap();
    std::fs::remove_file(root.join("device.key")).unwrap();
    let missing = start().await.unwrap();
    assert_ne!(original, missing.id());
    assert!(lock(&missing.inner.group_unreadable).is_some());
    missing.shutdown().await;
    assert_eq!(std::fs::read(&group).unwrap(), old_group);
    assert_eq!(std::fs::read(&settings).unwrap(), preferences);
    assert!(!crate::host::identity_recovery::notice(root, false).unwrap());

    std::fs::write(root.join("device.key"), b"cut").unwrap();
    let recovered = start().await.unwrap();
    assert_ne!(original, recovered.id());
    assert!(lock(&recovered.inner.group_unreadable).is_none());
    let new_device = recovered.id();
    let new_group = recovered.group_id().unwrap();
    recovered.shutdown().await;
    let stored = crate::config_module::group_store::load(&group, new_device)
        .unwrap()
        .unwrap();
    assert_eq!(stored.group(), new_group);
    assert_settings_after_identity_change(&preferences, &std::fs::read(settings).unwrap(), new_group, new_device);
    assert!(crate::host::identity_recovery::notice(root, false).unwrap());
}
