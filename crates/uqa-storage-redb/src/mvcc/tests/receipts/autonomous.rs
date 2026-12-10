//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

mod groups;

fn open(backend: &FaultBackend) -> RedbRecordStore {
    RedbRecordStore::new(Arc::new(
        Database::builder()
            .create_with_backend(backend.clone())
            .unwrap(),
    ))
    .unwrap()
}

fn allocated(store: &RedbRecordStore) -> u64 {
    let read = store.history.database.begin_read().unwrap();
    read_u64(&read.open_table(METADATA).unwrap(), "allocated").unwrap()
}

#[test]
fn uncertain_autonomous_publication_recovers_its_receipt_and_record_together() {
    let backend = FaultBackend::default();
    let control = StorageReadControl::with_limit(1 << 20);
    let store = open(&backend);
    let snapshot = store.snapshot(&control).unwrap();
    let original = snapshot.sequence();
    let prior_allocation = allocated(&store);
    let write = RecordWrite {
        key: b"header",
        expected: None,
        value: Some(b"retired"),
    };
    let prepared = PreparedRecordCommit::new_at_snapshot(&[write], &*snapshot, &control).unwrap();
    let id = StorageTransactionId::new(store.history.identity, prior_allocation + 1).unwrap();
    drop(snapshot);
    backend.fail_sync.store(true, Ordering::Relaxed);
    assert!(matches!(
        store.publish(&prepared, &control),
        Err(VersionError::AutonomousCommitIndeterminate(_))
    ));
    assert!(!backend.fail_sync.load(Ordering::Relaxed));
    drop(store);

    let reopened = open(&backend);
    let snapshot = reopened.snapshot(&control).unwrap();
    let record = snapshot.get(write.key, &control).unwrap();
    match reopened.commit_status(id, &control).unwrap() {
        CommitStatus::Unknown => {
            assert_eq!(allocated(&reopened), prior_allocation);
            assert_eq!(snapshot.sequence(), original);
            assert!(record.is_none());
        }
        CommitStatus::Committed(receipt) => {
            assert_eq!(allocated(&reopened), id.allocation());
            assert_eq!(receipt.fingerprint, prepared.fingerprint());
            assert_eq!(receipt.sequence, original.successor().unwrap());
            assert_eq!(snapshot.sequence(), receipt.sequence);
            let version = record.unwrap();
            assert_eq!(version.sequence(), receipt.sequence);
            assert_eq!(&***version.value().unwrap(), write.value.unwrap());
        }
        state => panic!("recovered a partial autonomous publication: {state:?}"),
    }
}

#[test]
fn rejected_autonomous_publication_leaves_no_allocation_or_record_revision() {
    let backend = FaultBackend::default();
    let control = StorageReadControl::with_limit(1 << 20);
    let store = open(&backend);
    let snapshot = store.snapshot(&control).unwrap();
    let write = RecordWrite {
        key: b"header",
        expected: None,
        value: Some(b"first"),
    };
    let prepared = PreparedRecordCommit::new_at_snapshot(&[write], &*snapshot, &control).unwrap();
    let published = store.publish(&prepared, &control).unwrap();
    let allocation = allocated(&store);
    let before = backend.write_counts().1;
    let second = RecordWrite {
        key: b"another-header",
        expected: None,
        value: Some(b"another retirement"),
    };
    let stale =
        PreparedRecordCommit::new_at_snapshot(&[second, write], &*snapshot, &control).unwrap();
    assert!(matches!(
        store.publish(&stale, &control),
        Err(VersionError::WriteConflict { .. })
    ));
    assert_eq!(backend.write_counts().1, before);
    assert_eq!(allocated(&store), allocation);
    assert_eq!(store.snapshot(&control).unwrap().sequence(), published);
    assert!(store
        .snapshot(&control)
        .unwrap()
        .get(second.key, &control)
        .unwrap()
        .is_none());
    assert!(snapshot.get(write.key, &control).unwrap().is_none());
    assert_eq!(store.reclaim_transaction_receipts(&control).unwrap(), 1);
    assert_eq!(
        store
            .snapshot(&control)
            .unwrap()
            .get(write.key, &control)
            .unwrap()
            .unwrap()
            .sequence(),
        published
    );
}

#[test]
fn changed_tuple_headers_sync_once_and_unchanged_headers_do_no_writes() {
    use std::num::NonZeroU32;
    use uqa_core::TupleLocation;
    use uqa_storage::{
        document_store::identifiers::DocumentIdNamespace,
        mvcc::{
            MultiXactStatus, TupleVersionMark, TupleVersionMarks, TupleXmax,
            VersionedKeyValueStore, VersionedSessionOptions,
        },
        KeyValueStore,
    };
    let backend = FaultBackend::default();
    let store = Arc::new(open(&backend));
    let control = StorageReadControl::with_limit(1 << 20);
    let session =
        VersionedKeyValueStore::new(store.clone(), None, VersionedSessionOptions::default());
    let peer = session.new_session();
    let table = DocumentIdNamespace {
        object: [3; 16],
        generation: [4; 16],
    };
    let location = TupleLocation::FIRST;
    let initial = TupleVersionMark {
        xmax: TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::ForUpdate),
        retiring_command: None,
    };
    let retired = TupleVersionMark {
        retiring_command: Some(0),
        ..initial
    };
    let key = store
        .tuple_mark_record_layout()
        .key(table, location, &control)
        .unwrap();
    peer.begin_read_transaction().unwrap();
    session.begin_transaction().unwrap();
    session.put(b"private", b"row").unwrap();
    session.savepoint("before_marks").unwrap();
    for (expected, next) in [(None, initial), (Some(initial), retired)] {
        let before = backend.write_counts();
        assert!(session
            .compare_exchange_mark(table, location, expected, next, &control)
            .unwrap());
        assert_eq!(backend.write_counts().1 - before.1, 1);
        assert_eq!(
            peer.read_mark(table, location, &control).unwrap(),
            Some(next)
        );
        assert!(peer.get(&key).unwrap().is_none());
    }
    let before = backend.write_counts();
    assert!(!session
        .compare_exchange_mark(table, location, Some(initial), retired, &control)
        .unwrap());
    assert!(session
        .compare_exchange_mark(table, location, Some(retired), retired, &control)
        .unwrap());
    assert_eq!(backend.write_counts(), before);
    session.rollback_to_savepoint("before_marks").unwrap();
    session.rollback_transaction().unwrap();
    peer.rollback_transaction().unwrap();
    assert!(peer.get(b"private").unwrap().is_none());
    assert_eq!(
        peer.read_mark(table, location, &control).unwrap(),
        Some(retired)
    );
    assert!(peer.get(&key).unwrap().is_some());

    // A live manual receipt keeps its slot. Once explicitly released, the next autonomous write reclaims it under the same capacity rule as a normal transaction.
    store.reclaim_transaction_receipts(&control).unwrap();
    store.set_receipt_retention_limit(1, &control).unwrap();
    let manual = store.allocate_transaction(&control).unwrap();
    let error = session
        .compare_exchange_mark(table, location, Some(retired), initial, &control)
        .unwrap_err();
    assert!(
        matches!(error, uqa_storage::StorageBackendError::Backend { source, .. }
        if matches!(source.downcast_ref::<VersionError>(), Some(VersionError::ReceiptRetentionExhausted { limit: 1 })))
    );
    assert_eq!(allocated(&store), manual.allocation());
    assert_eq!(
        peer.read_mark(table, location, &control).unwrap(),
        Some(retired)
    );
    store.abort(manual, &control).unwrap();
    store
        .acknowledge_transaction(ReceiptAcknowledgement::Aborted(manual), &control)
        .unwrap();
    assert!(session
        .compare_exchange_mark(table, location, Some(retired), initial, &control)
        .unwrap());
    assert_eq!(
        store.commit_status(manual, &control).unwrap(),
        CommitStatus::Unknown
    );
}
