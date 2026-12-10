//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        RecordCommitPublication, TupleVersionMarks, TupleVersionOrigin, TupleVersionRecord,
        VersionedKeyValueStore, VersionedSessionOptions,
    },
    KeyValueStore,
};

fn location(offset: u16) -> uqa_core::TupleLocation {
    uqa_core::TupleLocation::new(0, offset).unwrap()
}

fn origin(offset: u16) -> TupleVersionOrigin {
    TupleVersionOrigin {
        document: u64::from(offset),
        xmin: Some(7),
    }
}

fn assert_installed_directory(
    peer: &VersionedKeyValueStore,
    table: DocumentIdNamespace,
    last: u16,
    control: &StorageReadControl,
) {
    let mut seen = Vec::new();
    peer.installations()
        .unwrap()
        .visit_records(table, control, &mut |at, record| {
            seen.push((at, record));
            Ok(true)
        })
        .unwrap();
    assert_eq!(
        seen,
        (1..=last)
            .map(|offset| (
                location(offset),
                TupleVersionRecord::Installed(origin(offset))
            ))
            .collect::<Vec<_>>()
    );
}

/// A byte-store writer of the same tuple bytes still publishes an ordinary logical change.
fn rewrite_record(
    store: &SQLiteRecordStore,
    table: DocumentIdNamespace,
    at: uqa_core::TupleLocation,
    control: &StorageReadControl,
) -> RecordCommitPublication {
    let key = store
        .tuple_mark_record_layout()
        .key(table, at, control)
        .unwrap();
    let row = store
        .snapshot(control)
        .unwrap()
        .get(&key, control)
        .unwrap()
        .unwrap();
    let prepared = PreparedRecordCommit::new(
        &[RecordWrite {
            key: &key,
            expected: Some(row.sequence()),
            value: Some(row.value().unwrap()),
        }],
        control,
    )
    .unwrap();
    store
        .commit_with_catalog_revision(
            store.allocate_transaction(control).unwrap(),
            &prepared,
            control,
        )
        .unwrap()
}

#[rstest::rstest]
#[case::native(true, 0)]
#[case::key_value(false, 0)]
#[case::compressed_native(true, 2)]
#[case::compressed_key_value(false, 2)]
fn independent_observers_and_command_completion_synchronize_accepted_headers(
    #[case] native: bool,
    #[case] mode: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("tuple-command.db");
    let control = control();
    let store = Arc::new(records(&open(&path, mode), native, &control));
    let peer_store = Arc::new(reopen_records(&open(&path, mode), native, &control));
    let writer =
        VersionedKeyValueStore::new(store.clone(), None, VersionedSessionOptions::default());
    let peer =
        VersionedKeyValueStore::new(peer_store.clone(), None, VersionedSessionOptions::default());
    let table = DocumentIdNamespace {
        object: [3; 16],
        generation: [4; 16],
    };
    let header = || {
        peer_store
            .with(|connection| codec::header(connection, peer_store.identity))
            .unwrap()
    };
    let initial = header();
    let command = writer.begin_retirements().unwrap();
    let install = |offset| {
        writer.installations().unwrap().install_record(
            table,
            location(offset),
            origin(offset),
            None,
            Some(&command),
            &control,
        )
    };
    let assert_synchronized = || {
        let current = header();
        assert_eq!(current.sequence_durable, current.sequence);
    };

    peer.begin_read_transaction().unwrap();
    install(1).unwrap();
    install(2).unwrap();
    let first = header();
    assert!(first.sequence > initial.sequence);
    assert_eq!(first.catalog_sequence, initial.catalog_sequence);
    if mode == 0 {
        assert_eq!(first.sequence_durable, initial.sequence_durable);
    } else {
        assert_synchronized();
    }
    let exact = peer.record_snapshot().unwrap().sequence();
    peer.refresh_sql_snapshot(control.cancellation()).unwrap();
    assert_eq!(peer.record_snapshot().unwrap().sequence(), exact);
    peer.refresh_transaction_snapshot(control.cancellation())
        .unwrap();
    assert_eq!(peer.record_snapshot().unwrap().sequence(), first.sequence);
    assert_eq!(
        peer.change_version().unwrap(),
        Some(first.sequence.as_u64())
    );
    assert_eq!(
        peer.catalog_change_version().unwrap(),
        Some(initial.catalog_sequence.as_u64())
    );
    peer.rollback_transaction().unwrap();
    assert_eq!(
        peer.read_record(table, location(2), &control).unwrap(),
        Some(TupleVersionRecord::Installed(origin(2)))
    );
    assert_synchronized();

    install(3).unwrap();
    assert_installed_directory(&peer, table, 3, &control);
    assert_synchronized();
    install(4).unwrap();
    let cut = peer_store
        .capture_backup_snapshot(&control)
        .unwrap()
        .unwrap();
    assert_eq!(cut.records().sequence(), header().sequence);
    assert_synchronized();

    install(5).unwrap();
    let raw = rewrite_record(&peer_store, table, location(5), &control);
    assert_eq!(raw.previous_catalog, Some(initial.catalog_sequence));
    assert_eq!(header().catalog_sequence, raw.receipt.sequence);

    install(6).unwrap();
    control.cancellation().cancel();
    command.finish().unwrap();
    assert_synchronized();
    assert_eq!(header().catalog_sequence, raw.receipt.sequence);
    let fresh = super::control();
    let closed = writer.installations().unwrap().install_record(
        table,
        location(7),
        origin(7),
        None,
        Some(&command),
        &fresh,
    );
    assert!(closed.is_err());
    drop((cut, command, peer, writer, peer_store, store));
    let reopened = Arc::new(reopen_records(&open(&path, mode), native, &fresh));
    assert_eq!(
        reopened.snapshot(&fresh).unwrap().catalog_sequence(),
        raw.receipt.sequence
    );
    let reader = VersionedKeyValueStore::new(reopened, None, VersionedSessionOptions::default());
    assert_eq!(
        reader.read_record(table, location(6), &fresh).unwrap(),
        Some(TupleVersionRecord::Installed(origin(6)))
    );
    assert_eq!(
        reader.read_record(table, location(7), &fresh).unwrap(),
        None
    );
}
