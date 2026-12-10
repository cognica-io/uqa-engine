//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    allocated, open, Arc, CommitSequence, FaultBackend, Ordering, StorageReadControl, VersionError,
    VersionedPersistence,
};
use std::num::NonZeroU32;
use uqa_core::TupleLocation;
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        AutonomousRecordWriter, MultiXactStatus, TupleRetirementCommand, TupleVersionMark,
        TupleVersionMarks, TupleXmax, VersionedKeyValueStore, VersionedSessionOptions,
    },
};

const TABLE: DocumentIdNamespace = DocumentIdNamespace {
    object: [3; 16],
    generation: [4; 16],
};

fn location(offset: u16) -> TupleLocation {
    TupleLocation::new(0, offset).unwrap()
}

fn mark(command: u32) -> TupleVersionMark {
    TupleVersionMark {
        xmax: TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::NoKeyUpdate),
        retiring_command: Some(command),
    }
}

fn prepare_rows(
    store: &VersionedKeyValueStore,
    group: &TupleRetirementCommand,
    range: std::ops::RangeInclusive<u16>,
    control: &StorageReadControl,
) {
    for offset in range {
        assert!(store
            .prepare_retirement(group, TABLE, location(offset), None, mark(0), control)
            .unwrap());
    }
}

#[test]
fn observing_an_idle_publication_keeps_no_heap_allocation() {
    let records = open(&FaultBackend::default());
    let allocation = allocation_counter::measure(|| {
        records.before_tuple_read(b"unmodified header").unwrap();
    });
    assert_eq!((allocation.count_current, allocation.bytes_current), (0, 0));
}

#[test]
fn a_directory_scan_publishes_its_generations_pending_slots() {
    use uqa_storage::mvcc::{TupleVersionOrigin, TupleVersionRecord};

    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session = VersionedKeyValueStore::new(records, None, VersionedSessionOptions::default());
    let peer = session.new_session();
    let control = StorageReadControl::with_limit(1 << 20);
    let group = session.begin_retirements().unwrap();
    let installs = session.installations().unwrap();
    let directory = peer.installations().unwrap();
    let syncs = backend.write_counts().1;
    for offset in 1..=3 {
        let origin = TupleVersionOrigin {
            document: u64::from(offset),
            xmin: Some(7),
        };
        installs
            .install_record(
                TABLE,
                location(offset),
                origin,
                None,
                Some(&group),
                &control,
            )
            .unwrap();
    }
    let other = DocumentIdNamespace {
        generation: [5; 16],
        ..TABLE
    };
    directory
        .visit_records(other, &control, &mut |_, _| panic!("unrelated generation"))
        .unwrap();
    assert_eq!(backend.write_counts().1, syncs);
    let mut visited = Vec::new();
    directory
        .visit_records(TABLE, &control, &mut |location, record| {
            visited.push((location, record));
            Ok(visited.len() < 2)
        })
        .unwrap();
    assert_eq!(visited.len(), 2);
    for (at, record) in visited {
        assert_eq!(
            record,
            TupleVersionRecord::Installed(TupleVersionOrigin {
                document: u64::from(at.offset()),
                xmin: Some(7)
            })
        );
    }
    assert!(peer
        .read_record(TABLE, location(3), &control)
        .unwrap()
        .is_some());
    group.finish().unwrap();
    assert_eq!(backend.write_counts().1, syncs + 1);
}

#[test]
fn a_reader_publishes_the_complete_group_in_one_sync_and_old_snapshots_remain_pinned() {
    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session =
        VersionedKeyValueStore::new(records.clone(), None, VersionedSessionOptions::default());
    let peer = session.new_session();
    let control = StorageReadControl::with_limit(1 << 20);
    let original = records.snapshot(&control).unwrap();
    let group = session.begin_retirements().unwrap();
    let syncs = backend.write_counts().1;
    prepare_rows(&session, &group, 1..=3, &control);
    assert_eq!(
        records.snapshot(&control).unwrap().sequence(),
        original.sequence()
    );
    assert_eq!(peer.read_mark(TABLE, location(4), &control).unwrap(), None);
    assert_eq!(backend.write_counts().1, syncs);
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                assert_eq!(
                    peer.read_mark(TABLE, location(2), &control).unwrap(),
                    Some(mark(0))
                );
            })
            .join()
            .unwrap();
    });
    assert_eq!(backend.write_counts().1, syncs + 1);
    let current = records.snapshot(&control).unwrap();
    assert!(current.sequence() > original.sequence());
    assert_eq!(current.catalog_sequence(), original.catalog_sequence());
    for offset in 1..=3 {
        let key = records
            .tuple_mark_record_layout()
            .key(TABLE, location(offset), &control)
            .unwrap();
        assert!(original.get(&key, &control).unwrap().is_none());
        let record = current.get(&key, &control).unwrap().unwrap();
        assert_eq!(
            record.sequence().as_u64(),
            original.sequence().as_u64() + u64::from(offset)
        );
    }
    assert_eq!(
        session.committed_tuple_metadata(records.database_id()),
        Some(original.sequence().successor().unwrap()..=current.sequence())
    );
    prepare_rows(&session, &group, 4..=5, &control);
    let cancelled = control.clone();
    cancelled.cancellation().cancel();
    group.finish().unwrap();
    assert_eq!(backend.write_counts().1, syncs + 2);
    let control = StorageReadControl::with_limit(1 << 20);
    assert_eq!(
        peer.read_mark(TABLE, location(5), &control).unwrap(),
        Some(mark(0))
    );
    assert!(session
        .prepare_retirement(&group, TABLE, location(6), None, mark(1), &control)
        .is_err());
    assert!(session
        .prepare_retirement(&group, TABLE, location(5), Some(mark(0)), mark(0), &control)
        .is_err());
    assert_eq!(backend.write_counts().1, syncs + 2);
}

#[test]
fn backup_and_competing_writers_publish_prepared_retirements_at_their_boundaries() {
    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session =
        VersionedKeyValueStore::new(records.clone(), None, VersionedSessionOptions::default());
    let peer = session.new_session();
    let control = StorageReadControl::with_limit(1 << 20);
    let older = records.capture_backup_snapshot(&control).unwrap().unwrap();
    let group = session.begin_retirements().unwrap();
    prepare_rows(&session, &group, 1..=2, &control);
    let cut = records.capture_backup_snapshot(&control).unwrap().unwrap();
    assert_eq!(
        cut.records().sequence().as_u64(),
        older.records().sequence().as_u64() + 2
    );
    for offset in 1..=2 {
        let key = records
            .tuple_mark_record_layout()
            .key(TABLE, location(offset), &control)
            .unwrap();
        assert!(older.records().get(&key, &control).unwrap().is_none());
        assert!(cut.records().get(&key, &control).unwrap().is_some());
    }
    prepare_rows(&session, &group, 3..=4, &control);
    assert!(!peer
        .compare_exchange_mark(TABLE, location(3), None, mark(9), &control)
        .unwrap());
    assert!(peer
        .compare_exchange_mark(TABLE, location(3), Some(mark(0)), mark(9), &control)
        .unwrap());
    let second = peer.begin_retirements().unwrap();
    prepare_rows(&session, &group, 5..=6, &control);
    prepare_rows(&peer, &second, 7..=8, &control);
    let writer = records.allocate_transaction(&control).unwrap();
    assert_eq!(
        records.snapshot(&control).unwrap().sequence().as_u64(),
        cut.records().sequence().as_u64() + 7
    );
    records.abort(writer, &control).unwrap();
    group.finish().unwrap();
    second.finish().unwrap();
    assert_eq!(
        peer.read_mark(TABLE, location(3), &control).unwrap(),
        Some(mark(9))
    );
}

#[test]
fn an_uncertain_group_cannot_be_observed_or_acknowledged_as_a_success() {
    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session =
        VersionedKeyValueStore::new(records.clone(), None, VersionedSessionOptions::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let original = records.snapshot(&control).unwrap().sequence();
    let issued = allocated(&records);
    let group = session.begin_retirements().unwrap();
    prepare_rows(&session, &group, 1..=2, &control);
    backend.fail_sync.store(true, Ordering::Relaxed);
    assert!(session.read_mark(TABLE, location(1), &control).is_err());
    assert!(
        matches!(group.finish(), Err(VersionError::TupleRetirementFailed(cause)) if matches!(&*cause, VersionError::AutonomousCommitIndeterminate(_)))
    );
    drop(group);
    drop(session);
    drop(records);
    let reopened = Arc::new(open(&backend));
    let latest = reopened.snapshot(&control).unwrap().sequence();
    let all = latest == CommitSequence::from_u64(original.as_u64() + 2);
    assert!(all || latest == original);
    assert_eq!(allocated(&reopened), issued + if all { 2 } else { 0 });
    let peer = VersionedKeyValueStore::new(reopened, None, VersionedSessionOptions::default());
    for offset in 1..=2 {
        assert_eq!(
            peer.read_mark(TABLE, location(offset), &control).unwrap(),
            all.then(|| mark(0))
        );
    }
}

#[test]
fn power_loss_at_each_side_of_a_reader_observation_recovers_only_durable_groups() {
    use redb::StorageBackend;
    let synced = Arc::new(std::sync::Mutex::new(Vec::new()));
    let backend = FaultBackend {
        synced_image: Some(Arc::clone(&synced)),
        ..FaultBackend::default()
    };
    let records = Arc::new(open(&backend));
    let session =
        VersionedKeyValueStore::new(records.clone(), None, VersionedSessionOptions::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let group = session.begin_retirements().unwrap();
    prepare_rows(&session, &group, 1..=2, &control);
    let recover = |visible: bool| {
        let stable = synced.lock().unwrap().clone();
        let disk = FaultBackend::default();
        disk.set_len(u64::try_from(stable.len()).unwrap()).unwrap();
        disk.write(0, &stable).unwrap();
        let recovered = VersionedKeyValueStore::new(
            Arc::new(open(&disk)),
            None,
            VersionedSessionOptions::default(),
        );
        for offset in 1..=2 {
            assert_eq!(
                recovered
                    .read_mark(TABLE, location(offset), &control)
                    .unwrap(),
                visible.then(|| mark(0))
            );
        }
    };
    recover(false);
    let reader = session.new_session();
    assert_eq!(
        reader.read_mark(TABLE, location(1), &control).unwrap(),
        Some(mark(0))
    );
    recover(true);
    group.finish().unwrap();
}

#[test]
fn prepared_headers_can_finish_with_no_unreserved_statement_memory() {
    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session = VersionedKeyValueStore::new(records, None, VersionedSessionOptions::default());
    let control = StorageReadControl::with_limit(8192);
    let group = session.begin_retirements().unwrap();
    prepare_rows(&session, &group, 1..=3, &control);
    let remaining = control.memory().available();
    let held = control.memory().reserve(remaining).unwrap();
    group.finish().unwrap();
    drop(held);
    for offset in 1..=4 {
        assert_eq!(
            session
                .read_mark(TABLE, location(offset), &control)
                .unwrap(),
            (offset < 4).then(|| mark(0))
        );
    }
}

#[test]
fn receipt_capacity_publishes_the_admitted_prefix_before_reclamation() {
    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session =
        VersionedKeyValueStore::new(records.clone(), None, VersionedSessionOptions::default());
    let control = StorageReadControl::with_limit(1 << 20);
    records.set_receipt_retention_limit(3, &control).unwrap();
    let manual = records.allocate_transaction(&control).unwrap();
    let group = session.begin_retirements().unwrap();
    let syncs = backend.write_counts().1;
    prepare_rows(&session, &group, 1..=2, &control);
    assert_eq!(backend.write_counts().1, syncs + 1);
    prepare_rows(&session, &group, 3..=4, &control);
    group.finish().unwrap();
    assert_eq!(
        records.commit_status(manual, &control).unwrap(),
        super::CommitStatus::Pending
    );
    for offset in 1..=4 {
        assert_eq!(
            session
                .read_mark(TABLE, location(offset), &control)
                .unwrap(),
            Some(mark(0))
        );
    }
}

#[test]
fn a_command_cannot_prepare_a_header_for_an_independently_opened_database_copy() {
    use redb::StorageBackend;
    let first = FaultBackend::default();
    let first_records = Arc::new(open(&first));
    let bytes = {
        let mut bytes = vec![0; usize::try_from(first.len().unwrap()).unwrap()];
        first.read(0, &mut bytes).unwrap();
        bytes
    };
    let copy = FaultBackend::default();
    copy.set_len(u64::try_from(bytes.len()).unwrap()).unwrap();
    copy.write(0, &bytes).unwrap();
    let second_records = Arc::new(open(&copy));
    assert_eq!(first_records.database_id(), second_records.database_id());
    let first =
        VersionedKeyValueStore::new(first_records, None, VersionedSessionOptions::default());
    let second =
        VersionedKeyValueStore::new(second_records, None, VersionedSessionOptions::default());
    let control = StorageReadControl::with_limit(1 << 20);
    let command = first.begin_retirements().unwrap();
    assert!(matches!(
        second.prepare_retirement(&command, TABLE, location(1), None, mark(0), &control),
        Err(uqa_storage::StorageBackendError::Backend { source, .. }) if matches!(source.downcast_ref::<VersionError>(), Some(VersionError::WrongDatabase))
    ));
    command.finish().unwrap();
    for store in [first, second] {
        assert_eq!(store.read_mark(TABLE, location(1), &control).unwrap(), None);
    }
}

#[test]
fn one_row_of_workspace_handles_many_retirements() {
    let backend = FaultBackend::default();
    let records = Arc::new(open(&backend));
    let session = VersionedKeyValueStore::new(records, None, VersionedSessionOptions::default());
    let sizing = StorageReadControl::with_limit(1 << 20);
    let single = session.begin_retirements().unwrap();
    prepare_rows(&session, &single, 1..=1, &sizing);
    single.finish().unwrap();
    let tight = StorageReadControl::with_limit(sizing.memory().peak());
    let command = session.begin_retirements().unwrap();
    for offset in 2..=30 {
        let previous = session.read_mark(TABLE, location(offset), &tight).unwrap();
        assert!(session
            .prepare_retirement(&command, TABLE, location(offset), previous, mark(0), &tight)
            .unwrap());
    }
    command.finish().unwrap();
    assert_eq!(tight.memory().used(), 0);
    for offset in 2..=30 {
        assert_eq!(
            session.read_mark(TABLE, location(offset), &tight).unwrap(),
            Some(mark(0))
        );
    }
    let no_room = StorageReadControl::with_limit(0);
    let command = session.begin_retirements().unwrap();
    assert!(matches!(
        session.prepare_retirement(&command, TABLE, location(31), None, mark(0), &no_room),
        Err(uqa_storage::StorageBackendError::Memory(
            uqa_core::memory::MemoryError::Limit { .. }
        ))
    ));
    command.finish().unwrap();
    assert_eq!(
        session.read_mark(TABLE, location(31), &tight).unwrap(),
        None
    );
}
