//! Clipboard pause decisions and ordering of competing copies on resume.
use super::*;
use crate::api::AgentApi;
use crate::device_controls::{requests::wire_device, transactions::Requester};
use crate::node::{Node, lock};
use crate::snapshot_tests::{Displays, common, start_with_clip};
use oink_clipboard::{
    CapturedClipboard, ChangeHandler, ClipData, ClipSnapshot, ClipboardError, NativeSpec, Sensitivity,
};
use oink_test_support::clipboard::FakeClipboard;

/// An emergency pauses the clipboard at once (`emit_emergency_notice`); its
/// publication follows only after the native safety fence. A group-state
/// change in between (another member's layout edit, a membership change)
/// re-read the still-unpaused publication and resumed clipboard sharing until
/// the publication landed.
#[test]
fn a_state_change_before_the_publication_keeps_an_emergency_clipboard_pause() {
    crate::test_watchdog::run(
        module_path!(),
        "a_state_change_before_the_publication_keeps_an_emergency_clipboard_pause",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            let node = start_with_clip(
                &oink_test_support::network_config(root.path().join("a"), "a", 0),
                &Displays::new("a"),
                Some(Arc::new(FakeClipboard::new())),
            )
            .await;
            let clip = node.clipboard().unwrap().clone();
            assert!(!clip.shared.paused.load(Ordering::Acquire));
            // The owner's emergency decision and its direct clipboard pause, in
            // the order `originate_emergency` makes them. The publication is
            // written later, by the safety worker; here it is not written.
            let origin = Requester {
                device: node.id().into(),
                nonce: node.inner.boot.nonce,
            };
            lock(&node.inner.controls)
                .pause
                .emergency(origin, wire_device(origin.device), 1)
                .unwrap();
            clip.set_paused(true);
            assert!(
                !node.link_config().unwrap().applied().paused,
                "the emergency is not published yet"
            );
            // A group-state change handled before the publication.
            clip.config_state_changed(&node);
            assert!(
                clip.shared.paused.load(Ordering::Acquire),
                "a group-state change resumed the clipboard before the emergency was published"
            );
            node.shutdown().await;
        },
    );
}

type CaptureGate = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

/// Stop after reading the local clipboard, before handing the capture back
/// to the actor. Both devices can be held independently.
#[derive(Default)]
struct HeldCapture {
    clipboard: FakeClipboard,
    watch_paused: AtomicBool,
    gate: Mutex<Option<CaptureGate>>,
}

impl HeldCapture {
    fn written_clip(&self) -> Option<ClipId> {
        let marker = self.clipboard.marker()?;
        oink_clipboard::dedupe::parse_marker(&marker).map(|id| id.clip)
    }

    fn arm(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, capturing) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        assert!(self.gate.lock().unwrap().replace((entered, gate)).is_none());
        (capturing, release)
    }
}

impl ClipboardBackend for HeldCapture {
    fn change_count(&self) -> u64 {
        self.clipboard.change_count()
    }

    fn read(&self) -> Result<ClipSnapshot, ClipboardError> {
        self.clipboard.read()
    }

    fn capture(&self, data: &std::path::Path) -> Result<CapturedClipboard, ClipboardError> {
        let captured = self.clipboard.capture(data)?;
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.recv();
        }
        Ok(captured)
    }

    fn write(&self, items: &[ClipData], sensitivity: Sensitivity) -> Result<u64, ClipboardError> {
        self.clipboard.write(items, sensitivity)
    }

    fn write_native_guarded(&self, spec: NativeSpec, guard: content::ReaderGuard) -> Result<u64, ClipboardError> {
        self.clipboard.write_native_guarded(spec, guard)
    }

    fn set_watch_paused(&self, paused: bool) -> Result<(), ClipboardError> {
        self.watch_paused.store(paused, Ordering::Release);
        Ok(())
    }

    fn watch(&self, handler: ChangeHandler) -> Result<(), ClipboardError> {
        self.clipboard.watch(handler)
    }
}

fn text(value: &str) -> Vec<ClipData> {
    vec![ClipData::Text(value.into())]
}

async fn pair_by_id(root: &std::path::Path) -> [(Node, Arc<HeldCapture>); 2] {
    let start = |name: &'static str| async move {
        let backend = Arc::new(HeldCapture::default());
        let node = start_with_clip(
            &oink_test_support::network_config(root.join(name), name, 0),
            &Displays::new(name),
            Some(backend.clone()),
        )
        .await;
        (node, backend)
    };
    let mut pair = [start("one").await, start("two").await];
    common::pair(&pair[0].0, &pair[1].0).await;
    pair.sort_by_key(|(node, _)| node.id());
    pair
}

async fn pause_b(a: &Node, alpha: &HeldCapture, b: &Node, beta: &HeldCapture) {
    // Both clocks start the pause at 1. B has observed its native count:
    // observing a new count on receipt would reopen the quiet window.
    beta.clipboard.copy(text("B keeps"), Sensitivity::Normal);
    common::until("A recorded B's first offer", || {
        alpha.clipboard.items() == text("B keeps") && !a.clipboard().unwrap().activity().is_empty()
    })
    .await;
    b.set_local_paused(crate::device_controls::runtime::fresh_request_id(), true)
        .unwrap();
    // The owner can report a settled input pause while still saving settings,
    // before it queues the clipboard pause. A barrier then only drains earlier
    // commands. Wait for the actor to pause its watch before either side copies.
    common::until("B paused input and clipboard", || {
        let status = b.pause_status();
        status.paused && !status.settling && beta.watch_paused.load(Ordering::Acquire)
    })
    .await;
    b.clipboard().unwrap().settle().await;
}

async fn received(handle: &ClipHandle, id: ClipId) {
    // FileLinks admits the offer when decoded. The actor barrier then covers
    // this entire poll, including any write it started.
    common::until("offer received", || handle.shared.links.offer_current(id.origin, id)).await;
    handle.settle().await;
}

#[test]
fn resume_capture_preserves_the_source_for_the_first_copy() {
    crate::test_watchdog::run(
        module_path!(),
        "resume_capture_preserves_the_source_for_the_first_copy",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            // B wins a tie. Deliver A2 strictly inside B's resume capture.
            let [(a, alpha), (b, beta)] = pair_by_id(root.path()).await;
            pause_b(&a, &alpha, &b, &beta).await;
            let (copying, send_copy) = alpha.arm();
            alpha.clipboard.copy(text("A while paused"), Sensitivity::Normal);
            copying.await.unwrap();
            let (resuming, finish_resume) = beta.arm();
            b.set_local_paused(crate::device_controls::runtime::fresh_request_id(), false)
                .unwrap();
            resuming.await.unwrap();
            send_copy.send(()).unwrap();
            let handle = b.clipboard().unwrap();
            received(handle, ClipId { origin: a.id(), seq: 2 }).await;
            assert!(
                handle.shared.native_target.lock().unwrap().is_none(),
                "B started writing A's copy while still capturing its own"
            );
            finish_resume.send(()).unwrap();
            common::until("A read B's winning resume offer", || {
                alpha.clipboard.items() == text("B keeps") && beta.clipboard.items() == text("B keeps")
            })
            .await;
            alpha.clipboard.copy(text("A after resume"), Sensitivity::Normal);
            common::until("first copy after resume reaches B", || {
                beta.clipboard.items() == text("A after resume")
            })
            .await;
            assert_eq!(beta.written_clip(), Some(ClipId { origin: a.id(), seq: 3 }));
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}

#[test]
fn resume_rebinds_the_winning_offer_received_while_paused() {
    crate::test_watchdog::run(
        module_path!(),
        "resume_rebinds_the_winning_offer_received_while_paused",
        Some(4),
        async {
            let root = tempfile::tempdir().unwrap();
            // A wins the tie this time. B receives A2 before resume cancels
            // all bindings, and cannot count on another stream opening.
            let [(b, beta), (a, alpha)] = pair_by_id(root.path()).await;
            pause_b(&a, &alpha, &b, &beta).await;
            beta.clipboard.copy(text("B while paused"), Sensitivity::Normal);
            alpha.clipboard.copy(text("A while paused"), Sensitivity::Normal);
            let handle = b.clipboard().unwrap();
            let a2 = ClipId { origin: a.id(), seq: 2 };
            received(handle, a2).await;
            let (resuming, finish_resume) = beta.arm();
            b.set_local_paused(crate::device_controls::runtime::fresh_request_id(), false)
                .unwrap();
            resuming.await.unwrap();
            assert_eq!(beta.clipboard.items(), text("B while paused"));
            assert_eq!(handle.activity().len(), 1, "only B1 was recorded before resume");
            assert!(
                !handle.shared.links.offer_current(a.id(), a2),
                "resume must revoke the old binding"
            );
            finish_resume.send(()).unwrap();
            // B2 must be the next record. The barrier following that record
            // covers delivery of the retained A2 in the same actor turn.
            common::until("B recorded its resume capture", || handle.activity().len() >= 2).await;
            handle.settle().await;
            assert!(
                handle.shared.links.offer_current(a.id(), a2),
                "A2 won with a cancelled binding"
            );
            common::until("B reads A's retained offer", || {
                beta.clipboard.items() == text("A while paused")
            })
            .await;
            assert_eq!(beta.written_clip(), Some(a2));
            assert_eq!(alpha.clipboard.items(), beta.clipboard.items());
            a.shutdown().await;
            b.shutdown().await;
        },
    );
}
