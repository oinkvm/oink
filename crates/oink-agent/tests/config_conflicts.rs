#![cfg(debug_assertions)]
mod common;
use oink_agent as test_agent;
use oink_agent::{
    config_module::group_store::{self, StoredGroupState},
    node::{Node, NodeOptions},
};
use oink_foundation::DeviceId;
use oink_network::{group_state::State, identity::Identity, wire_identity};
use oink_protocol::v1::{
    self, Message, RawValue, dto, retained,
    schema::{WireDto, WireValue},
};
use std::{path::Path, sync::Arc};

const EXTRA_REGISTER: u32 = 1000;

fn options(root: &Path, name: &str) -> NodeOptions {
    NodeOptions {
        net: oink_test_support::network_config(root.join(name), name, 0),
        input: Arc::new(oink_test_support::input::FakeInput::new()),
        displays: Vec::new(),
        display_backend: None,
        clipboard: None,
        mode_switch_in_callback: true,
        capture_reports_key_repeat: true,
        cursor_trail: false,
    }
}

#[test]
fn released_strict_peer_accepts_the_exchange_in_both_directions() {
    use oink_network::admission;

    let writer = Identity::generate();
    let old = Identity::generate();
    let base = State::create(&writer, "writer", "test", 1).unwrap();
    let roster = base.roster().add(&writer, old.id(), "old", "test", 2).unwrap();
    let base = base.with_roster(&roster).unwrap();
    for original_writer in [writer.id(), old.id()] {
        let new_state = State::verify(branch(&base, original_writer, true), roster.anchor()).unwrap();
        let old_state = State::verify(branch(&base, original_writer, false), roster.anchor()).unwrap();
        let hash = [19; 32];

        // This is the unchanged merge used by released v1 peers. Both registers
        // have valid digests but the original fork is fatal to their C0.
        let legacy_merge = |incoming: &State| -> v1::Result<()> {
            for register in incoming.wire().registers()?.0 {
                if let Some(current) = old_state.register(register.kind()?)? {
                    retained::merge_register(&current, &register)?;
                }
            }
            retained::merge_extensions(old_state.wire().raw(), incoming.wire().raw(), &[1, 2, 3])?;
            Ok(())
        };
        assert_eq!(legacy_merge(&new_state).unwrap_err().code, v1::ErrorCode::StateConflict);

        // New dialer sends a roster, so the old responder would merge its own
        // registers with themselves before returning its original full snapshot.
        let Message::ConfigRequest(request) = admission::request_roster(&new_state, writer.id(), hash, 0).unwrap()
        else {
            panic!("expected a request");
        };
        assert!(request.state().unwrap().is_none());
        assert!(request.roster().unwrap().is_some());
        let legacy_accepted = admission::receive_request(&old_state, &request, old.id(), writer.id(), hash).unwrap();
        assert_eq!(legacy_accepted.wire(), old_state.wire());
        let Message::ConfigReply(reply) = admission::reply(&legacy_accepted, old.id(), hash, 0).unwrap() else {
            panic!("expected a reply");
        };
        let accepted = admission::receive_reply(&new_state, &new_state, &reply, writer.id(), old.id(), hash).unwrap();
        let Message::ConfigDone(done) = admission::done(&accepted.acknowledged, hash).unwrap() else {
            panic!("expected Done");
        };
        admission::receive_done(&legacy_accepted, &done, hash).unwrap();
        legacy_merge(&accepted.merged.legacy_view(&Default::default()).unwrap()).unwrap();

        // Old dialer sends its full snapshot. The new responder repairs first and
        // includes the greater revisions directly in its compatible Reply.
        let Message::ConfigRequest(request) = admission::request(&old_state, old.id(), hash, 0).unwrap() else {
            panic!("expected a request");
        };
        let reply = admission::receive_request(&new_state, &request, writer.id(), old.id(), hash)
            .unwrap()
            .legacy_view(&Default::default())
            .unwrap();
        legacy_merge(&reply).unwrap();
        assert_eq!(reply.layout().unwrap(), accepted.merged.layout().unwrap());
        assert_eq!(reply.layout().unwrap().version().unwrap().counter().unwrap(), 3);
        assert_eq!(
            reply
                .register(EXTRA_REGISTER)
                .unwrap()
                .unwrap()
                .version()
                .unwrap()
                .counter()
                .unwrap(),
            2
        );
    }
}

#[test]
fn exhausted_counter_converges_for_new_peers_and_keeps_legacy_snapshot_usable() {
    let a = Identity::generate();
    let b = Identity::generate();
    let base = State::create(&a, "a", "test", 1).unwrap();
    let roster = base.roster().add(&a, b.id(), "b", "test", 2).unwrap();
    let base = base.with_roster(&roster).unwrap();
    let saturated = |enabled| {
        let state = branch(&base, a.id(), enabled);
        let mut raw = state.raw().clone();
        let mut registers = state.registers().unwrap().0;
        let layout = registers
            .iter_mut()
            .find(|register| register.kind().unwrap() == 2)
            .unwrap();
        let mut register = layout.raw().clone();
        let mut version = layout.version().unwrap().into_raw();
        version.insert(1, u64::MAX.write());
        register.insert(3, RawValue::Map(version));
        register.insert(6, retained::register_digest(&register).unwrap().write());
        *layout = dto::Register::from_raw(register).unwrap();
        raw.insert(2, RawValue::Array(registers.iter().map(WireValue::write).collect()));
        State::verify(dto::GroupState::from_raw(raw).unwrap(), roster.anchor()).unwrap()
    };
    let first = saturated(true);
    let second = saturated(false);
    let winner = first.merge(second.wire(), b.id(), a.id()).unwrap().layout().unwrap();
    assert_eq!(
        winner,
        second.merge(first.wire(), a.id(), b.id()).unwrap().layout().unwrap()
    );
    let (loser, other) = if first.layout().unwrap() == winner {
        (second, first)
    } else {
        (first, second)
    };
    let prior = loser.layout().unwrap();
    // An old peer with the losing fork must keep the exact saturated value it
    // reported. The view sent on its C0 can still carry other repaired state.
    let merged = loser.merge(other.wire(), b.id(), a.id()).unwrap();
    let sent = merged
        .legacy_view(&[(2, prior.clone())].into())
        .unwrap()
        .layout()
        .unwrap();
    assert_eq!(retained::merge_register(&prior, &sent).unwrap(), prior);
}

fn branch(base: &State, writer: DeviceId, enabled: bool) -> dto::GroupState {
    let base_layout = base.layout().unwrap();
    let layout = retained::edit_register(
        &base_layout,
        &base_layout.version().unwrap(),
        wire_identity::device(writer),
        |raw| {
            raw.insert(4, RawValue::Map([(6, enabled.write())].into()));
            Ok(())
        },
    )
    .unwrap();
    let version =
        dto::ConfigVersion::from_raw([(1, 1u64.write()), (3, wire_identity::device(writer).write())].into()).unwrap();
    let mut extra: v1::RawMap = [
        (1, EXTRA_REGISTER.write()),
        (3, version.write()),
        (4, RawValue::Map([(1, enabled.write())].into())),
    ]
    .into();
    extra.insert(6, retained::register_digest(&extra).unwrap().write());
    let mut raw = base.wire().raw().clone();
    let mut registers = base.wire().registers().unwrap().0;
    registers.retain(|register| register.kind().unwrap() != 2);
    registers.push(layout);
    registers.push(dto::Register::from_raw(extra).unwrap());
    registers.sort_by_key(|register| register.kind().unwrap());
    raw.insert(2, RawValue::Array(registers.iter().map(WireValue::write).collect()));
    raw.insert(100, enabled.write());
    dto::GroupState::from_raw(raw).unwrap()
}

fn store(path: &Path, device: DeviceId, state: dto::GroupState) {
    group_store::save(
        &path.join(group_store::STATE_FILE),
        &StoredGroupState::new(device, state).unwrap(),
    )
    .unwrap();
}

#[test]
fn split_config_still_admits_and_converges_with_writer_offline() {
    common::watchdog::run(
        module_path!(),
        "split_config_still_admits_and_converges_with_writer_offline",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let a = options(root.path(), "a");
            let b = options(root.path(), "b");
            let alice = Identity::load_or_create(&a.net.data_dir).unwrap();
            let bob = Identity::load_or_create(&b.net.data_dir).unwrap();
            let writer = Identity::generate();
            let base = State::create(&writer, "offline writer", "test", 1).unwrap();
            let roster = base.roster().add(&writer, alice.id(), "a", "test", 2).unwrap();
            let roster = roster.add(&writer, bob.id(), "b", "test", 3).unwrap();
            let base = base.with_roster(&roster).unwrap();
            let a_path = a.net.data_dir.clone();
            let b_path = b.net.data_dir.clone();
            store(&a_path, alice.id(), branch(&base, writer.id(), true));
            store(&b_path, bob.id(), branch(&base, writer.id(), false));

            let a = Node::start_with_fake_platform(a).await.unwrap();
            let b = Node::start_with_fake_platform(b).await.unwrap();
            let a_config = a.link_config().unwrap();
            let address = b.links().unwrap().local_addr();
            a_config.set_member_address(b.id(), address.to_string()).unwrap();
            let read = |path: &Path, device| {
                group_store::load(&path.join(group_store::STATE_FILE), device)
                    .unwrap()
                    .unwrap()
                    .state
            };
            tokio::time::timeout(std::time::Duration::from_secs(4), async {
                common::until("matching durable layout, optional register and group extension", || {
                    a_config.peer_boot(b.id()).is_some()
                        && b.link_config().unwrap().peer_boot(a.id()).is_some()
                        && read(&a_path, a.id()) == read(&b_path, b.id())
                })
                .await;
            })
            .await
            .expect("valid conflicting config must reach Ready and converge");
            assert!(a_config.peer_boot(b.id()).is_some());
            let state = State::verify(read(&a_path, a.id()), roster.anchor()).unwrap();
            assert_eq!(state.layout().unwrap().version().unwrap().counter().unwrap(), 3);
            assert_eq!(
                state
                    .register(EXTRA_REGISTER)
                    .unwrap()
                    .unwrap()
                    .version()
                    .unwrap()
                    .counter()
                    .unwrap(),
                2
            );
            b.shutdown().await;
            a.shutdown().await;
        },
    );
}
