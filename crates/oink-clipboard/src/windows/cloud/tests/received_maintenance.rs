//! Drive the production deadlines and callback queue without sleeping.
use super::*;

#[test]
fn only_confirmed_empty_batches_release_every_table_and_reject_late_discovery() {
    let _serial = SERIAL.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
    let delivery = service
        .publish(
            vec![entry("a", 3, false), entry("b", 3, false)],
            Bytes::new(3),
            Instant::now(),
        )
        .unwrap();
    reader_catalog(&service, &delivery);
    let id = delivery.id;
    let old = {
        let mut journal = service.received.lock().unwrap();
        journal.consumed.entry(id).or_default().insert(0);
        journal.moves.insert(id, moved::State::Retained);
        journal.deliveries[&id][0].clone()
    };
    let pin = native::ReaderPin::new(&delivery).unwrap();
    std::fs::remove_file(delivery.file_path(0)).unwrap();
    service.received_sweep();
    assert_eq!(service.received.lock().unwrap().deliveries[&id].len(), 2);
    std::fs::remove_file(delivery.file_path(1)).unwrap();
    service.received_sweep();
    assert!(service.received.lock().unwrap().sources.contains_key(&id));
    drop(pin);
    service.run_due(Instant::now());
    assert!(!service.deliveries.lock().unwrap().contains_key(&id));
    assert!(native::ReaderPin::new(&delivery).is_err());
    service.received_observe(id, 0, crate::received::Reader::Unknown, true, false);
    let mut loaded = received::Journal::load(&service.root).unwrap();
    loaded.merge_discovered(id, [(0, old)].into());
    for journal in [&*service.received.lock().unwrap(), &loaded] {
        assert!(journal.retired.contains(&id));
        assert!(journal.deliveries.is_empty() && journal.sources.is_empty());
        assert!(journal.consumed.is_empty() && journal.moves.is_empty() && journal.cancelled.is_empty());
        assert!(journal.opens.is_empty() && journal.cleanup_complete.is_empty() && journal.cleanup_inflight.is_empty());
    }
}

#[test]
fn over_limit_publication_leaves_room_for_the_next_small_delivery() {
    let _serial = SERIAL.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
    let first = one_shot_delivery(&service);
    let before = std::fs::read(service.root.with_extension("received")).unwrap();
    service.received.lock().unwrap().test_limit = Some(before.len() + 512);
    let files = first.contents();
    let error = service
        .publish(files.descriptor_entries().unwrap().unwrap(), files, Instant::now())
        .err()
        .unwrap();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert_eq!(std::fs::read(service.root.with_extension("received")).unwrap(), before);
    {
        let journal = service.received.lock().unwrap();
        assert_eq!((journal.deliveries.len(), journal.sources.len()), (1, 1));
        assert!(journal.cancelled.is_empty() && journal.retired.is_empty());
    }
    assert_eq!(service.deliveries.lock().unwrap().len(), 1);
    service
        .publish(vec![entry("small", 1, false)], Bytes::new(1), Instant::now())
        .unwrap();
    assert_eq!(received::Journal::load(&service.root).unwrap().deliveries.len(), 2);
}

#[test]
fn idle_and_progress_deadlines_never_scan_or_flush() {
    static QUERIES: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn info(h: HANDLE, k: i32, b: *mut c_void, s: u32, n: *mut u32) -> i32 {
        QUERIES.fetch_add(1, Ordering::Relaxed);
        // SAFETY: same fixture-owned handle and bounded output.
        unsafe { owned_info(h, k, b, s, n) }
    }
    let _serial = SERIAL.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), info);
    let now = Instant::now();
    service
        .publish(vec![entry("idle", 3, false)], Bytes::new(3), now)
        .unwrap();
    let saves = service.received.lock().unwrap().saves.get();
    QUERIES.store(0, Ordering::Relaxed);
    *PROGRESS_SERVICE.lock().unwrap() = Arc::downgrade(&service);
    service.track_request(1, pending_request(), now);
    for second in [9, 10, 19, 20, 21, 30, 3600, 7200] {
        if second == 21 {
            service.untrack_request(1);
        }
        let at = now + Duration::from_secs(second);
        PROGRESS_UNLOCKED.store(false, Ordering::Relaxed);
        service.run_due(at);
        service.progress_due(at);
        assert_eq!(PROGRESS_UNLOCKED.load(Ordering::Relaxed), matches!(second, 10 | 20));
    }
    *PROGRESS_SERVICE.lock().unwrap() = Weak::new();
    assert_eq!(QUERIES.load(Ordering::Relaxed), 0);
    assert_eq!(service.received.lock().unwrap().saves.get(), saves);
}

#[test]
fn reconnect_reconciles_offline_move_and_removed_empty_directory() {
    let _serial = SERIAL.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
    let delivery = service
        .publish(
            vec![entry("empty", 0, true), entry("body", 3, false)],
            Bytes::new(3),
            Instant::now(),
        )
        .unwrap();
    let target = temp.path().join("moved");
    service.deliveries.lock().unwrap().clear();
    std::fs::remove_dir(delivery.file_path(0)).unwrap();
    std::fs::rename(delivery.file_path(1), &target).unwrap();
    *service.received.lock().unwrap() = received::Journal::load(&service.root).unwrap();
    service.recover_received().unwrap();
    assert!(target.exists());
    assert!(
        received::Journal::load(&service.root)
            .unwrap()
            .retired
            .contains(&delivery.id)
    );
}

#[test]
fn age_cleanup_runs_hourly_and_skips_never() {
    let _serial = SERIAL.lock().unwrap();
    let setting = CleanupSetting::days7();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
    let now = Instant::now();
    service.queue.configure(now);
    for hour in 1..=3 {
        let delivery = service
            .publish(vec![entry(&format!("aged-{hour}"), 3, false)], Bytes::new(3), now)
            .unwrap();
        service
            .received
            .lock()
            .unwrap()
            .deliveries
            .get_mut(&delivery.id)
            .unwrap()[0]
            .life = crate::received::Item::new(1);
        service.run_due(now + Duration::from_secs(hour * 3600 - 1));
        assert!(delivery.file_path(0).exists());
        if hour == 3 {
            drop(setting);
            service.queue.configure(now + Duration::from_secs(hour * 3600 - 1));
            service.run_due(now + Duration::from_secs(hour * 3600));
            assert!(delivery.file_path(0).exists());
            break;
        }
        service.run_due(now + Duration::from_secs(hour * 3600));
        assert!(!delivery.file_path(0).exists());
    }
}

#[test]
fn directory_removal_and_close_are_targeted_and_pending_publication_blocks_retirement() {
    let _serial = SERIAL.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
    let delivery = service
        .publish(vec![entry("folder", 0, true)], Bytes::new(0), Instant::now())
        .unwrap();
    reader_catalog(&service, &delivery);
    let id = delivery.id;
    let relative = {
        let mut journal = service.received.lock().unwrap();
        journal
            .sources
            .get_mut(&id)
            .unwrap()
            .pending
            .insert(crate::model::NodeId(1));
        journal.deliveries[&id][0].path.clone()
    };
    let unrelated = service
        .publish(vec![entry("other", 1, false)], Bytes::new(1), Instant::now())
        .unwrap();
    std::fs::remove_file(unrelated.file_path(0)).unwrap();
    service.received_observe(id, 0, crate::received::Reader::App, true, false);
    std::fs::remove_dir(delivery.file_path(0)).unwrap();
    service.queue.change(|work| {
        work.paths.insert(relative);
    });
    service.run_due(Instant::now());
    {
        let mut journal = service.received.lock().unwrap();
        assert!(journal.deliveries[&id][0].deleted);
        assert!(!journal.deliveries[&unrelated.id][0].deleted);
        journal.sources.get_mut(&id).unwrap().pending.clear();
    }
    service.queue.change(|work| {
        work.batches.insert(id);
    });
    service.run_due(Instant::now());
    assert!(service.received.lock().unwrap().sources.contains_key(&id));
    service.received_observe(id, 0, crate::received::Reader::App, false, false);
    service.run_due(Instant::now());
    assert!(service.received.lock().unwrap().retired.contains(&id));
}

#[test]
fn failed_flush_is_retried_once_without_another_file_event() {
    let _serial = SERIAL.lock().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
    let delivery = service
        .publish(vec![entry("file", 1, false)], Bytes::new(1), Instant::now())
        .unwrap();
    let before = Instant::now();
    let saves = {
        let mut journal = service.received.lock().unwrap();
        journal.deliveries.get_mut(&delivery.id).unwrap()[0].handed_off = true;
        journal.test_limit = Some(1);
        assert!(journal.save(&service.root).is_err());
        journal.test_limit = None;
        journal.saves.get()
    };
    service.run_due(before + Duration::from_secs(59));
    assert_eq!(service.received.lock().unwrap().saves.get(), saves);
    service.run_due(Instant::now() + Duration::from_secs(60));
    service.run_due(Instant::now() + Duration::from_secs(120));
    assert_eq!(service.received.lock().unwrap().saves.get(), saves + 1);
    assert!(received::Journal::load(&service.root).unwrap().deliveries[&delivery.id][0].handed_off);
}

#[test]
fn locked_cancellation_and_move_finish_on_their_own_deadline() {
    let _serial = SERIAL.lock().unwrap();
    for cancel in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let (service, _) = fake_with_info(temp.path().join("CloudFiles"), owned_info);
        let delivery = service
            .publish(vec![entry("file", 1, false)], Bytes::new(1), Instant::now())
            .unwrap();
        let path = delivery.file_path(0);
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let before = Instant::now();
        if cancel {
            service.cancel_received(delivery.id);
        } else {
            let offer = Offer {
                created: Instant::now(),
                service: service.clone(),
                entries: delivery.entries(),
                contents: delivery.contents(),
                prepared: Mutex::new(Some(delivery.clone())),
                cancelled: AtomicBool::new(false),
                virtual_files: true,
            };
            offer.move_completed().unwrap();
        }
        drop(lock);
        service.run_due(before + Duration::from_secs(59));
        assert!(path.exists());
        service.run_due(Instant::now() + Duration::from_secs(60));
        assert!(!path.exists());
        assert!(
            received::Journal::load(&service.root)
                .unwrap()
                .retired
                .contains(&delivery.id)
        );
    }
}
