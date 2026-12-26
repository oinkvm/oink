//! Recording native backend: no Windows hooks, windows or cursor operations.
use super::*;
use oink_foundation::{
    Point, Rect, Size,
    display::DisplayInfo,
    input::{CaptureMode, FeelProfile, InputEvent, SourceKind},
};
use oink_input::{EventHandler, InputBackend, InputError, InputPermissions};
use oink_test_support::input::PendingMode;
use std::sync::Mutex;

struct RecordingInput {
    fake: oink_test_support::input::FakeInput,
    release: Mutex<Option<mpsc::Receiver<()>>>,
    entered: mpsc::Sender<()>,
    modes: Mutex<Vec<(PendingMode, std::thread::ThreadId)>>,
    shortcut_parks: Mutex<Vec<Point>>,
}
struct InjectionRelease(mpsc::Sender<()>);
impl InjectionRelease {
    fn send(&self, value: ()) -> Result<(), mpsc::SendError<()>> {
        self.0.send(value)
    }
}
impl Drop for InjectionRelease {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
impl InputBackend for RecordingInput {
    fn start(&self, handler: EventHandler) -> Result<(), InputError> {
        self.fake.start(handler)
    }
    fn stop(&self) {
        self.fake.stop();
    }
    fn set_mode(&self, mode: CaptureMode) -> Result<(), InputError> {
        self.fake.set_mode(mode)?;
        self.modes
            .lock()
            .unwrap()
            .push((PendingMode::Set(mode), std::thread::current().id()));
        Ok(())
    }
    fn park_for_pointer_shortcut(&self, park: Point) -> Result<(), InputError> {
        self.shortcut_parks.lock().unwrap().push(park);
        self.set_mode(CaptureMode::Remote { park })
    }
    fn restore_local(&self, at: Point) -> Result<(), InputError> {
        self.fake.restore_local(at)?;
        self.modes
            .lock()
            .unwrap()
            .push((PendingMode::RestoreLocal(at), std::thread::current().id()));
        Ok(())
    }
    fn inject(&self, event: &InjectEvent) -> Result<(), InputError> {
        if let Some(release) = self.release.lock().unwrap().take() {
            self.entered.send(()).unwrap();
            // The sender drops on assertion unwind too. Keep the gate closed
            // until explicit release; elapsed test scheduling is not release.
            let _ = release.recv();
        }
        self.fake.inject(event)
    }
    fn cursor_position(&self) -> Result<Point, InputError> {
        self.fake.cursor_position()
    }
    fn feel_profile(&self) -> FeelProfile {
        self.fake.feel_profile()
    }
    fn permissions(&self) -> InputPermissions {
        self.fake.permissions()
    }
}

fn recording_backend() -> Arc<RecordingInput> {
    let (entered, _rx) = mpsc::channel();
    let backend = Arc::new(RecordingInput {
        fake: oink_test_support::input::FakeInput::new(),
        release: Mutex::new(None),
        entered,
        modes: Mutex::default(),
        shortcut_parks: Mutex::default(),
    });
    backend.start(Arc::new(|_| Disposition::Pass)).unwrap();
    backend
}

fn peer_focus(driver: &Driver, remote: &Adapter) -> Message {
    Message::Control(ControlMsg::FocusState {
        lock_state: None,
        epoch: 5,
        holder: peer(),
        scope: Some(input_scope(driver)),
        session: Some(remote.routing_session()),
    })
}

#[test]
fn rejoin_send_failure_cannot_park_after_the_second_detach() {
    enum Reopen {
        Full,
        ClosedWriter,
        ClosedReader,
        Live,
    }
    for reopen in [Reopen::Full, Reopen::ClosedWriter, Reopen::ClosedReader, Reopen::Live] {
        let backend = recording_backend();
        let mut h = Harness::with_backend(backend.clone());
        h.driver.command(InputCommand::LocalDisplays(vec![fixture_display()]));
        let (_first, _) = h.outbound(1);
        let (writer, _) = h.inbound(1);
        let remote = remote();
        opening(&writer, &remote, true);
        h.attach();
        let at = Point::new(990., 300.);
        h.driver.adapter.return_pointer_home();
        h.driver.outputs(None);
        h.driver.adapter.set_cursor(at);
        h.driver.message(peer(), peer_focus(&h.driver, &remote));
        // A cursor read is a FIFO barrier. Leave ReleaseAll for the next poll,
        // so we can change the stream after opening but before reattachment.
        h.driver.inject.read_cursor(0).recv().unwrap();
        assert!(matches!(backend.fake.mode(), Some(CaptureMode::Remote { .. })));
        backend.modes.lock().unwrap().clear();
        h.driver.command(InputCommand::OutboundGone { peer: peer() });
        h.driver.inject.read_cursor(0).recv().unwrap();
        assert_eq!(backend.fake.mode(), Some(CaptureMode::Local));
        let (reader, _) = h.outbound(2);
        assert!(h.driver.pairs[&peer()].releasing);
        match reopen {
            Reopen::Full => {
                // The cached FocusState rejoins Remote. Its earlier Send fails
                // synchronously and recursively decides Local before SetMode.
                let stream = &h.driver.pairs[&peer()].outbound.as_ref().unwrap().0;
                let bytes = encode(&Message::Control(ControlMsg::UserActivity)).unwrap();
                while stream.post(bytes.as_slice()).is_ok() {}
                assert_eq!(stream.post(bytes), Err(PostError::Full));
            }
            Reopen::ClosedWriter => reader.cancel(),
            Reopen::ClosedReader => writer.cancel(),
            Reopen::Live => {}
        }
        h.poll();
        h.driver.inject.read_cursor(0).recv().unwrap();
        let modes: Vec<_> = backend.modes.lock().unwrap().iter().map(|m| m.0).collect();
        let local = PendingMode::RestoreLocal(at);
        if matches!(reopen, Reopen::Live) {
            assert_eq!(h.driver.adapter.focus().holder, peer());
            assert!(matches!(backend.fake.mode(), Some(CaptureMode::Remote { .. })));
            continue;
        }
        assert_eq!(h.driver.adapter.focus().holder, h.driver.local);
        assert!(!h.driver.adapter.attached(peer()));
        assert_eq!(backend.fake.mode(), Some(CaptureMode::Local), "{modes:?}");
        assert_eq!(backend.cursor_position().unwrap(), at);
        if matches!(reopen, Reopen::Full) {
            assert_eq!(modes, [local, local]);
        } else {
            assert_eq!(modes, [local], "a closed pair must never reattach");
        }
    }
}

#[test]
fn late_focus_state_cannot_park_after_writer_closed_before_close_notice() {
    let backend = recording_backend();
    let mut h = Harness::with_backend(backend.clone());
    let (reader, _) = h.outbound(1);
    let (writer, _) = h.inbound(1);
    let remote = remote();
    opening(&writer, &remote, true);
    h.attach();
    reader.cancel();
    h.driver.message(peer(), peer_focus(&h.driver, &remote));
    h.driver.inject.read_cursor(0).recv().unwrap();
    assert!(!h.driver.adapter.attached(peer()));
    assert_eq!(h.driver.adapter.focus().holder, h.driver.local);
    assert!(backend.modes.lock().unwrap().is_empty());
}

#[test]
fn queued_modes_in_one_batch_keep_their_order() {
    let backend = recording_backend();
    let mut h = Harness::with_backend(backend.clone());
    h.driver.command(InputCommand::LocalDisplays(vec![fixture_display()]));
    let (_reader, _) = h.outbound(1);
    let (writer, _) = h.inbound(1);
    opening(&writer, &remote(), true);
    h.attach();
    h.driver.adapter.move_pointer_to(peer()).unwrap();
    h.driver.adapter.return_pointer_home();
    h.driver.outputs(None);
    h.driver.inject.read_cursor(0).recv().unwrap();
    let modes: Vec<_> = backend.modes.lock().unwrap().iter().map(|m| m.0).collect();
    assert!(matches!(
        modes.as_slice(),
        [
            PendingMode::Set(CaptureMode::Remote { .. }),
            PendingMode::RestoreLocal(_)
        ]
    ));
    assert_eq!(backend.fake.mode(), Some(CaptureMode::Local));
}

#[test]
fn failed_pointer_shortcut_send_cannot_park_after_detach() {
    let backend = recording_backend();
    let mut h = Harness::with_backend(backend.clone());
    h.driver.command(InputCommand::LocalDisplays(vec![fixture_display()]));
    let (reader, _) = h.outbound(1);
    let (writer, _) = h.inbound(1);
    opening(&writer, &remote(), true);
    h.attach();
    reader.cancel();
    h.driver.command(InputCommand::MovePointerTo(peer()));
    h.driver.inject.read_cursor(0).recv().unwrap();
    assert!(!h.driver.adapter.attached(peer()));
    assert_eq!(h.driver.adapter.focus().holder, h.driver.local);
    assert!(backend.shortcut_parks.lock().unwrap().is_empty());
    assert_eq!(backend.fake.mode(), Some(CaptureMode::Local));
}

#[test]
fn failed_drag_handoff_cannot_park_after_detach() {
    use oink_foundation::{clipboard::ClipData, content::ClipId, input::MouseButton};
    use oink_routing::{DndEvent, dnd::DND_SEQ_BIT};

    let backend = recording_backend();
    let mut h = Harness::with_backend(backend.clone());
    // No native drag worker. Dropping ordinary commands retires their fences.
    h.driver.main = crate::threads::main_channel().0;
    h.driver.command(InputCommand::LocalDisplays(vec![fixture_display()]));
    h.driver.command(InputCommand::DndAvailable(true));
    let (reader, _) = h.outbound(1);
    let (writer, _) = h.inbound(1);
    let mut remote = remote();
    remote.set_dnd_available(true);
    opening(&writer, &remote, true);
    h.attach();
    let at = Point::new(999., 300.);
    h.driver.adapter.return_pointer_home();
    h.driver.outputs(None);
    h.driver.adapter.set_cursor(at);
    for event in [
        InputEvent::Button {
            button: MouseButton::Left,
            pressed: true,
        },
        InputEvent::PointerDelta { dx: 100., dy: 0. },
    ] {
        h.driver.event(&CapturedEvent {
            physical: true,
            event,
            source: SourceKind::Mouse,
            time_us: 0,
            cursor: Some(at),
        });
        h.settle_clip_check();
    }
    let id = ClipId {
        origin: h.driver.local,
        seq: DND_SEQ_BIT | 1,
    };
    h.driver.command(InputCommand::DndEvent(DndEvent::Detected {
        id,
        items: vec![ClipData::Text("drag".into())],
    }));
    assert_eq!(h.driver.adapter.dnd_state_name(), "leaving");
    let epoch = h.driver.adapter.focus().epoch;
    reader.cancel();
    h.driver
        .command(InputCommand::DndEvent(DndEvent::SourceHeld { id, epoch, ok: true }));
    h.driver.inject.read_cursor(0).recv().unwrap();
    assert_eq!(h.driver.adapter.focus().epoch, epoch + 1);
    assert!(!h.driver.adapter.attached(peer()));
    assert_eq!(h.driver.adapter.focus().holder, h.driver.local);
    assert_eq!(backend.fake.mode(), Some(CaptureMode::Local));
    assert_eq!(backend.cursor_position().unwrap(), at);
}

#[test]
fn pointer_shortcut_reaches_native_queue_with_secondary_display_physical_park() {
    let backend = recording_backend();
    let mut h = Harness::with_backend(backend.clone());
    let local = h.driver.local;
    let secondary = DisplayInfo {
        key: "left".into(),
        is_primary: false,
        bounds: Rect::new(-2560., -420., 2560., 1440.),
        pixel_width: 2560,
        pixel_height: 1440,
        reference_extent: Some(Size::new(320., 180.)),
        ..fixture_display()
    };
    let displays = vec![fixture_display(), secondary];
    h.driver.command(InputCommand::LocalDisplays(displays.clone()));
    let layout = Arc::new(oink_display::layout::Layout::auto(&[
        (local, displays),
        (peer(), vec![fixture_display()]),
    ]));
    h.driver.snapshots.layout.publish(RouterLayout {
        group: oink_foundation::GroupId([0; 16]),
        owners: Arc::default(),
        version: fixture_version(),
        topology: oink_routing::TopologyLayout::from_layout(&layout, &Default::default()),
        layout,
        devices: BTreeSet::from([local, peer()]),
    });
    h.driver.refresh();
    let (_reader, _) = h.outbound(1);
    let (writer, _) = h.inbound(1);
    opening(&writer, &remote(), true);
    h.attach();
    h.driver.adapter.router_mut().set_cursor(Point::new(-886., 108.));
    h.driver.command(InputCommand::MovePointerTo(peer()));
    assert_eq!(h.driver.adapter.router().focus().holder, peer());
    let done = Arc::new(std::sync::atomic::AtomicU8::new(0));
    h.driver.inject.push(InjectItem::UpdateFence(done.clone()));
    let until = Instant::now() + Duration::from_secs(2);
    while done.load(Ordering::Acquire) == 0 {
        assert!(Instant::now() < until);
        std::thread::yield_now();
    }
    assert_eq!(*backend.shortcut_parks.lock().unwrap(), [Point::new(-1280., 300.)]);
}

#[test]
fn handoff_parks_on_capture_owner_and_older_queued_restore_cannot_uncover_it() {
    handoff(true, false);
}

#[test]
fn disabling_callback_modes_preserves_queued_restore_then_park_order() {
    handoff(false, false);
}

#[test]
fn incoming_shared_mouse_hides_a_mouse_local_receiver_and_own_motion_restores_only_its_cursor() {
    handoff(true, true);
}

#[test]
fn incoming_shared_mouse_handoff_does_not_require_twenty_polls_to_take_three_milliseconds() {
    handoff_scheduled(true, true, true);
}

fn handoff(immediate: bool, local_mouse: bool) {
    handoff_scheduled(immediate, local_mouse, false);
}

fn handoff_scheduled(immediate: bool, local_mouse: bool, freeze_poll_clock: bool) {
    let (release, blocked) = mpsc::channel();
    let (entered, entered_rx) = mpsc::channel();
    let backend = Arc::new(RecordingInput {
        fake: oink_test_support::input::FakeInput::new(),
        release: Mutex::new(Some(blocked)),
        entered,
        modes: Mutex::new(Vec::new()),
        shortcut_parks: Mutex::default(),
    });
    backend.start(Arc::new(|_| Disposition::Pass)).unwrap();
    let mut h = Harness::with_backend(backend.clone());
    // Drop before the harness joins its injection worker, including on panic.
    let release = InjectionRelease(release);
    h.driver.snapshots.mode_switch_in_callback = immediate;
    let local = h.driver.local;
    let display = DisplayInfo {
        key: "screen".into(),
        name: "screen".into(),
        bounds: Rect::new(0., 0., 1000., 1000.),
        pixel_width: 1000,
        pixel_height: 1000,
        reference_extent: Some(Size::new(300., 300.)),
        rotation_deg: 0,
        is_primary: true,
        is_builtin: false,
        is_virtual: false,
    };
    h.driver.command(InputCommand::LocalDisplays(vec![display.clone()]));
    let layout = Arc::new(oink_display::layout::Layout::auto(&[
        (local, vec![display.clone()]),
        (peer(), vec![display]),
    ]));
    h.driver.snapshots.layout.publish(RouterLayout {
        group: oink_foundation::GroupId([0; 16]),
        owners: Arc::default(),
        version: fixture_version(),
        topology: oink_routing::TopologyLayout::from_layout(&layout, &Default::default()),
        layout,
        devices: BTreeSet::from([local, peer()]),
    });
    h.driver.refresh();
    let (mut read, _datagrams) = h.outbound(1);
    let (write, _motion) = h.inbound(1);
    opening(&write, &remote(), true);
    h.attach();
    drain(&mut read);
    if local_mouse {
        let mut settings = (*h.driver.settings).clone();
        settings.mouse_mode = oink_foundation::input::InputMode::Local;
        h.driver.snapshots.settings.publish(settings);
        h.driver.refresh();
        // Incoming motion requires an accepted, scoped group focus record.
        // A fresh instance at epoch zero intentionally rejects remote input.
        h.driver.message(
            peer(),
            Message::Control(ControlMsg::FocusEnter {
                epoch: 1,
                display: "screen".into(),
                pos: Point::new(995., 500.),
                scope: Some(input_scope(&h.driver)),
                pointer_source: Some(peer()),
            }),
        );
    }

    // A slow native injection must not delay the mode change on the hook thread.
    h.driver.inject.push(InjectItem::Inject {
        event: InjectEvent::MoveRelative { dx: 0., dy: 0. },
        from: Some(peer()),
    });
    entered_rx.recv().unwrap();
    backend.modes.lock().unwrap().clear();
    // A return from the previous crossing is still queued when the user leaves again.
    h.driver.inject.push(InjectItem::RestoreLocal {
        at: Point::new(990., 500.),
    });
    backend.fake.set_cursor(Point::new(995., 500.));
    h.driver.adapter.router_mut().set_cursor(Point::new(995., 500.));
    let poll_at = h.driver.now;
    for seq in 0..20 {
        if local_mouse {
            write
                .post(encode(&Message::Input(InputMsg::Motion { seq, dx: 30., dy: 0. })).unwrap())
                .unwrap();
            if freeze_poll_clock {
                h.driver.poll(poll_at);
            } else {
                h.poll();
            }
            // The injection worker is deliberately blocked above, including
            // the FIFO cursor read. Poll count is not elapsed time: drive the
            // owner's read deadline explicitly, without sleeping or retrying.
            let pending = h
                .driver
                .cursor
                .pending
                .as_ref()
                .expect("cursor read waits behind injection");
            let deadline = pending.at + super::super::cursor::MAX_WAIT;
            h.driver.poll(deadline - Duration::from_nanos(1));
            assert!(h.driver.cursor.pending.is_some());
            assert_eq!(h.driver.adapter.router().focus().holder, local);
            h.driver.poll(deadline);
        } else {
            h.driver.event(&CapturedEvent {
                physical: true,
                event: InputEvent::PointerDelta { dx: 100., dy: 0. },
                source: SourceKind::Mouse,
                time_us: 0,
                cursor: Some(Point::new(999., 500.)),
            });
            // Windows resolves the edge with a fresh clip on the ordinary owner turn.
            h.settle_clip_check();
        }
        if h.driver.adapter.router().focus().holder == peer() {
            break;
        }
    }
    assert_eq!(h.driver.adapter.router().focus().holder, peer());
    assert!(
        drain(&mut read)
            .iter()
            .any(|m| matches!(m, Message::Control(ControlMsg::FocusEnter { .. })))
    );
    let mode = backend.fake.mode();
    let changes = backend.modes.lock().unwrap().clone();
    if immediate && !local_mouse {
        assert!(
            matches!(mode, Some(CaptureMode::Remote { .. })),
            "FocusEnter was posted after the owner decision, but native mode is {mode:?}"
        );
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].1,
            std::thread::current().id(),
            "handoff must use the capture owner"
        );
        let Some(CaptureMode::Remote { park }) = mode else {
            unreachable!()
        };
        assert_eq!(backend.cursor_position().unwrap(), park);
    } else {
        assert_eq!(mode, Some(CaptureMode::Local));
        assert!(changes.is_empty(), "callback mode option was ignored");
    }

    release.send(()).unwrap();
    h.driver.inject.push(InjectItem::ReleaseAll { peer: peer() });
    let until = Instant::now() + Duration::from_secs(2);
    while h.driver.inject.take_released().is_none() {
        assert!(Instant::now() < until, "injection barrier did not complete");
        std::thread::yield_now();
    }
    let Some(CaptureMode::Remote { park }) = backend.fake.mode() else {
        panic!("completed handoff is not Remote");
    };
    assert_eq!(backend.cursor_position().unwrap(), park);
    assert!(backend.shortcut_parks.lock().unwrap().is_empty(), "edge handoff");
    if immediate && !local_mouse {
        assert_eq!(
            backend.fake.mode(),
            mode,
            "older restore must not show the parked cursor"
        );
        assert_eq!(
            *backend.modes.lock().unwrap(),
            changes,
            "stale restore reached the native backend"
        );
    } else {
        let changes = backend.modes.lock().unwrap();
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].0, PendingMode::RestoreLocal(Point::new(990., 500.)));
        assert_eq!(changes[1].0, PendingMode::Set(CaptureMode::Remote { park }));
        assert_ne!(changes[0].1, std::thread::current().id());
        assert_eq!(changes[0].1, changes[1].1);
    }
    if local_mouse {
        let focus = h.driver.adapter.router().focus();
        drain(&mut read);
        assert_eq!(
            h.driver.event(&CapturedEvent {
                physical: true,
                event: InputEvent::PointerDelta { dx: -5., dy: 2. },
                source: SourceKind::Mouse,
                time_us: 0,
                cursor: None,
            }),
            Disposition::Pass
        );
        assert_eq!(backend.fake.mode(), Some(CaptureMode::Local));
        assert_eq!(h.driver.adapter.router().focus(), focus);
        assert!(!drain(&mut read).iter().any(|m| matches!(
            m,
            Message::Input(_) | Message::TimedInput { .. } | Message::Control(ControlMsg::FocusEnter { .. })
        )));
    }
}

#[test]
fn owner_apply_ack_waits_for_native_work_and_publishes_owner_preference() {
    let (release, blocked) = mpsc::channel();
    let (entered, entered_rx) = mpsc::channel();
    let backend = Arc::new(RecordingInput {
        fake: oink_test_support::input::FakeInput::new(),
        release: Mutex::new(Some(blocked)),
        entered,
        modes: Mutex::new(Vec::new()),
        shortcut_parks: Mutex::default(),
    });
    backend.start(Arc::new(|_| Disposition::Pass)).unwrap();
    let mut h = Harness::with_backend(backend);
    let release = InjectionRelease(release);
    h.driver.inject.push(InjectItem::Inject {
        event: InjectEvent::MoveRelative { dx: 0., dy: 0. },
        from: None,
    });
    entered_rx.recv().unwrap();
    let (reply, applied) = mpsc::sync_channel(1);
    let mut routing = (*h.driver.settings).clone();
    routing.game_mode_preference = GameMode::On;
    routing.mouse_mode = oink_foundation::input::InputMode::Local;
    routing.keyboard_mode = oink_foundation::input::InputMode::Disabled;
    h.driver.command(InputCommand::ApplyOwnerPreferences {
        explicit_game_selection: false,
        expected_emergency_sequence: 0,
        routing,
        input_transform: oink_foundation::input_transform::InputTransform::initial("macos"),
        accept_contacts: false,
        reply,
    });
    assert!(matches!(applied.try_recv(), Err(mpsc::TryRecvError::Empty)));
    let status = h.driver.shared.status.load();
    assert!(status.keyboard_disabled);
    assert_eq!(status.mouse_mode, oink_foundation::input::InputMode::Local);
    assert_eq!(
        h.driver.adapter.router().config().settings.game_mode_preference,
        GameMode::On
    );
    release.send(()).unwrap();
    loop {
        h.poll();
        if let Ok(result) = applied.try_recv() {
            assert_eq!(
                result.unwrap(),
                super::super::super::OwnerInputApplied {
                    cleanup_pending: false,
                    emergency_sequence: status.emergency_sequence,
                    local_emergency_sequence: status.local_emergency_sequence
                }
            );
            break;
        }
        std::thread::yield_now();
    }
}

#[test]
fn native_mouse_guard_tracks_owner_mode_and_pause_without_erasing_preference() {
    let mut h = Harness::new();
    let mut settings = h.driver.adapter.router().config().settings.clone();
    settings.mouse_mode = oink_foundation::input::InputMode::Disabled;
    h.driver.adapter.router_mut().set_settings(settings);
    assert!(CaptureLoop::mouse_disabled(&h.driver));
    h.driver.paused = true;
    assert!(!CaptureLoop::mouse_disabled(&h.driver));
    h.driver.paused = false;
    assert!(CaptureLoop::mouse_disabled(&h.driver));
}
