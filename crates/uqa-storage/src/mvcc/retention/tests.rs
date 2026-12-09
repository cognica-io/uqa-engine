//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Admission retains live predecessors without blocking view destruction during collection.

use super::*;

#[test]
fn independent_captures_read_concurrently_and_share_the_published_lease() {
    use std::sync::mpsc;
    use std::time::Duration;
    let registry = Arc::new(SnapshotRegistry::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let sequence = CommitSequence::from_u64(2);
    let (entered, reading) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let (published, captured) = mpsc::channel();
    std::thread::scope(|scope| {
        let registry = &registry;
        let control = &control;
        let first = scope.spawn(move || {
            registry.capture(control, || {
                entered.send(()).unwrap();
                resume.recv().unwrap();
                Ok(sequence)
            })
        });
        reading.recv().unwrap();
        let second = scope.spawn(move || {
            let lease = registry.capture(control, || Ok(sequence)).unwrap();
            published.send(()).unwrap();
            lease
        });
        let observed = captured.recv_timeout(Duration::from_secs(10));
        release.send(()).unwrap();
        let first = first.join().unwrap().unwrap();
        let second = second.join().unwrap();
        assert!(
            observed.is_ok(),
            "a peer snapshot waited for an independent file read"
        );
        assert!(Arc::ptr_eq(&first, &second));
    });
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn independent_allowances_own_snapshot_retention_separately() {
    let registry = Arc::new(SnapshotRegistry::default());
    let first_control = StorageReadControl::with_limit(1 << 20);
    let second_control = StorageReadControl::with_limit(1 << 20);
    let sequence = CommitSequence::from_u64(2);
    let first = registry.capture(&first_control, || Ok(sequence)).unwrap();
    let second = registry.capture(&second_control, || Ok(sequence)).unwrap();
    assert!(second_control.memory().used() > 0);
    assert!(!Arc::ptr_eq(&first, &second));
    let zero = StorageReadControl::with_limit(0);
    assert!(registry.capture(&zero, || Ok(sequence)).is_err());
    drop(first);
    assert_eq!(first_control.memory().used(), 0);
    assert_eq!(
        registry.reclaim(&first_control, Ok).unwrap(),
        Some(sequence)
    );
    drop(second);
    assert_eq!(second_control.memory().used(), 0);
}

#[test]
fn dropped_snapshot_releases_memory_while_collection_is_admitted() {
    let registry = Arc::new(SnapshotRegistry::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let lease = registry
        .capture(&control, || Ok(CommitSequence::from_u64(2)))
        .unwrap();
    assert!(control.memory().used() > 0);
    registry
        .reclaim(&control, |oldest| {
            assert_eq!(oldest, Some(CommitSequence::from_u64(2)));
            drop(lease);
            assert_eq!(control.memory().used(), 0);
            Ok(())
        })
        .unwrap();
}

#[test]
fn failed_capture_releases_a_snapshot_dropped_by_its_physical_read() {
    let registry = Arc::new(SnapshotRegistry::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let lease = registry
        .capture(&control, || Ok(CommitSequence::from_u64(2)))
        .unwrap();
    let result = registry.capture(&control, || {
        drop(lease);
        assert_eq!(control.memory().used(), 0);
        Err(VersionError::WrongDatabase)
    });
    assert!(matches!(result, Err(VersionError::WrongDatabase)));
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn physical_reader_can_release_its_lease_while_collection_waits_for_write() {
    use std::{sync::mpsc, time::Duration};
    let registry = Arc::new(SnapshotRegistry::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let physical = parking_lot::RwLock::new(());
    let lease = registry
        .capture(&control, || Ok(CommitSequence::from_u64(2)))
        .unwrap();
    let (entered, collecting) = mpsc::channel();
    std::thread::scope(|scope| {
        let read = physical.read();
        let collector = scope.spawn(|| {
            registry.reclaim(&control, |oldest| {
                assert_eq!(oldest, Some(CommitSequence::from_u64(2)));
                entered.send(()).unwrap();
                let _write = physical.write();
                Ok(())
            })
        });
        collecting.recv_timeout(Duration::from_secs(30)).unwrap();
        drop(lease);
        assert_eq!(control.memory().used(), 0);
        drop(read);
        collector.join().unwrap().unwrap();
    });
}

#[test]
fn autonomous_metadata_boundaries_reuse_retention_without_advancing_records() {
    use crate::mvcc::MetadataEpoch;
    let records = Arc::new(SnapshotRegistry::<CommitSequence>::default());
    let metadata = Arc::new(SnapshotRegistry::<MetadataEpoch>::default());
    let control = StorageReadControl::with_limit(1024);
    let record = records
        .capture(&control, || Ok(CommitSequence::from_u64(7)))
        .unwrap();
    let old = metadata
        .capture(&control, || Ok(MetadataEpoch::INITIAL))
        .unwrap();
    let next = metadata
        .capture(&control, || old.sequence().successor())
        .unwrap();
    assert_eq!(record.sequence(), CommitSequence::from_u64(7));
    assert_eq!(
        metadata.reclaim(&control, Ok).unwrap(),
        Some(MetadataEpoch::INITIAL)
    );
    drop(old);
    assert_eq!(
        metadata.reclaim(&control, Ok).unwrap(),
        Some(next.sequence())
    );
    drop(next);
    assert_eq!(metadata.reclaim(&control, Ok).unwrap(), None);
    assert_eq!(
        records.reclaim(&control, Ok).unwrap(),
        Some(record.sequence())
    );
    drop(record);
    assert_eq!(control.memory().used(), 0);
    assert!(MetadataEpoch::from_u64(u64::MAX).successor().is_err());
}

#[test]
fn live_clones_retain_the_oldest_boundary_and_collection_allows_drop() {
    let registry = Arc::new(SnapshotRegistry::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let first = registry
        .capture(&control, || Ok(CommitSequence::from_u64(2)))
        .unwrap();
    let retained = control.memory().used();
    assert!(retained > 0);
    let clone = registry
        .capture(&control, || Ok(CommitSequence::from_u64(2)))
        .unwrap();
    assert!(Arc::ptr_eq(&first, &clone));
    assert_eq!(control.memory().used(), retained);
    let newer = registry
        .capture(&control, || Ok(CommitSequence::from_u64(4)))
        .unwrap();
    drop(first);
    registry
        .reclaim(&control, |oldest| {
            assert_eq!(oldest, Some(CommitSequence::from_u64(2)));
            drop(clone);
            Ok(())
        })
        .unwrap();
    assert_eq!(
        registry.reclaim(&control, Ok).unwrap(),
        Some(newer.sequence())
    );
    drop(newer);
    assert_eq!(registry.reclaim(&control, Ok).unwrap(), None);
    assert_eq!(control.memory().used(), 0);
}

#[test]
fn failed_or_cancelled_capture_publishes_no_lease_and_horizons_reject_future_anchors() {
    let registry = Arc::new(SnapshotRegistry::default());
    let zero = StorageReadControl::with_limit(0);
    assert!(registry
        .capture(&zero, || Ok(CommitSequence::from_u64(1)))
        .is_err());
    let control = StorageReadControl::with_limit(1 << 20);
    assert_eq!(registry.reclaim(&control, Ok).unwrap(), None);
    assert!(registry
        .capture(&control, || Err(VersionError::WrongDatabase))
        .is_err());
    assert_eq!(registry.reclaim(&control, Ok).unwrap(), None);
    let horizon = ReclamationHorizon::new(
        CommitSequence::from_u64(4),
        Some(CommitSequence::from_u64(2)),
    )
    .unwrap();
    assert!(horizon.anchor(CommitSequence::INITIAL).is_err());
    assert!(horizon.anchor(CommitSequence::from_u64(3)).is_err());
    assert_eq!(
        horizon.anchor(CommitSequence::from_u64(2)).unwrap(),
        CommitSequence::from_u64(2)
    );
    assert!(ReclamationHorizon::new(
        CommitSequence::from_u64(1),
        Some(CommitSequence::from_u64(2))
    )
    .is_err());
    control.cancellation().cancel();
    assert!(registry
        .capture(&control, || panic!("cancelled capture reached persistence"))
        .is_err());
}

#[test]
fn capture_cannot_read_a_sequence_during_collection_and_waits_are_cancellable() {
    use std::sync::mpsc;
    use std::time::Duration;
    let registry = Arc::new(SnapshotRegistry::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let (entered, collecting) = mpsc::channel();
    let (release, released) = mpsc::channel();
    std::thread::scope(|scope| {
        let collector_registry = Arc::clone(&registry);
        let collector_control = control.clone();
        let collector = scope.spawn(move || {
            collector_registry.reclaim(&collector_control, |_| {
                entered.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(30)).unwrap();
                Ok(())
            })
        });
        collecting.recv_timeout(Duration::from_secs(30)).unwrap();
        let cancelled = StorageReadControl::with_limit(1 << 20);
        let (starting, started) = mpsc::channel();
        let (completed, result) = mpsc::channel();
        let waiting_registry = Arc::clone(&registry);
        let waiting_control = cancelled.clone();
        let waiting = scope.spawn(move || {
            starting.send(()).unwrap();
            let result = waiting_registry.capture(&waiting_control, || {
                panic!("capture entered a collector's physical boundary")
            });
            completed.send(result.is_err()).unwrap();
        });
        started.recv_timeout(Duration::from_secs(30)).unwrap();
        cancelled.cancellation().cancel();
        assert!(result.recv_timeout(Duration::from_secs(30)).unwrap());
        waiting.join().unwrap();
        release.send(()).unwrap();
        collector.join().unwrap().unwrap();
    });
    assert!(registry
        .capture(&control, || Ok(CommitSequence::from_u64(1)))
        .is_ok());
}
