//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ManagedConnection, SQLiteRecordStore};
use std::{num::NonZeroU32, sync::Arc};
use uqa_core::{memory::BudgetedVec, TupleLocation};
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace,
    mvcc::{
        MultiXactMember, MultiXactMembers, MultiXactStatus, MultiXactStore, TupleMarkChange,
        TupleVersionMarks, TupleXmax, VersionedKeyValueStore, VersionedPersistence,
        VersionedSessionOptions,
    },
    read_control::StorageReadControl,
    KeyValueStore,
};

#[rstest::rstest]
#[case::file(0)]
#[case::encrypted(1)]
#[case::compressed(2)]
#[case::compressed_encrypted(3)]
fn physical_sqlite_transactions_publish_headers_independently_of_data(#[case] mode: usize) {
    use crate::{Catalog, SQLiteStorageBackend};
    use uqa_storage::PersistentStorageBackend;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("physical-headers.db");
    let control = StorageReadControl::with_limit(4 << 20);
    let owner = DocumentIdNamespace {
        object: [3; 16],
        generation: [4; 16],
    };
    let location = TupleLocation::new(0, 1).unwrap();
    let locker = TupleXmax::single(NonZeroU32::new(501).unwrap(), MultiXactStatus::ForShare);
    let committed_mark = {
        let writer = crate::mvcc::tests::file_connection(&path, mode);
        Catalog::open(writer.clone()).unwrap();
        let observer = crate::mvcc::tests::file_connection(&path, mode);
        let backend = SQLiteStorageBackend::new(writer.clone());
        let marks = backend
            .tuple_version_marks()
            .expect("physical tuple headers");
        writer.begin_transaction().unwrap();
        writer.savepoint("before_update").unwrap();
        assert!(SQLiteRecordStore::for_native(&observer, &control).is_err());
        writer
            .with(|db| Ok(db.execute("INSERT INTO _metadata VALUES ('private-row', 'data')", [])?))
            .unwrap();
        let changed = marks
            .change_mark(owner, location, TupleMarkChange::Lock(locker), &control)
            .unwrap();
        assert_eq!(
            observer.read_mark(owner, location, &control).unwrap(),
            Some(changed)
        );
        assert!(!observer
            .with(|db| Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM _metadata WHERE key = 'private-row')",
                [],
                |row| row.get::<_, bool>(0),
            )?))
            .unwrap());
        writer.rollback_to_savepoint("before_update").unwrap();
        let mut members = BudgetedVec::new(control.memory());
        for id in [501, 502] {
            members
                .push(MultiXactMember {
                    xid: NonZeroU32::new(id).unwrap(),
                    status: MultiXactStatus::ForShare,
                })
                .unwrap();
        }
        let members = MultiXactMembers::new(members, &control).unwrap();
        let group = backend
            .multi_xacts()
            .expect("physical MultiXacts")
            .create_multi_xact(&members, &control)
            .unwrap();
        let changed = marks
            .change_mark(
                owner,
                location,
                TupleMarkChange::Lock(TupleXmax::MultiXact(group)),
                &control,
            )
            .unwrap();
        writer.rollback_transaction().unwrap();
        assert_eq!(
            observer
                .multi_xact_members(group, &control)
                .unwrap()
                .unwrap()
                .members(),
            members.members()
        );
        assert_eq!(
            observer.read_mark(owner, location, &control).unwrap(),
            Some(changed)
        );
        changed
    };
    let reopened = crate::mvcc::tests::file_connection(&path, mode);
    assert_eq!(
        reopened.read_mark(owner, location, &control).unwrap(),
        Some(committed_mark)
    );
    reopened
        .bind_native_records(VersionedSessionOptions::default())
        .unwrap();
    assert_eq!(
        reopened.read_mark(owner, location, &control).unwrap(),
        Some(committed_mark)
    );
    let group = committed_mark.xmax.raw();
    let members = reopened
        .multi_xact_members(group, &control)
        .unwrap()
        .unwrap();
    assert_eq!(members.members().len(), 2);
    assert!(reopened.create_multi_xact(&members, &control).unwrap() > group);
}

#[test]
fn physical_memory_header_reader_does_not_need_the_writers_sqlite_connection() {
    let writer = ManagedConnection::open_in_memory().unwrap();
    crate::Catalog::open(writer.clone()).unwrap();
    let observer = writer.new_session();
    let owner = DocumentIdNamespace {
        object: [1; 16],
        generation: [2; 16],
    };
    let location = TupleLocation::FIRST;
    let control = StorageReadControl::with_limit(4 << 20);
    writer.begin_transaction().unwrap();
    let locker = TupleXmax::single(NonZeroU32::MIN, MultiXactStatus::ForShare);
    let mark = writer
        .change_mark(owner, location, TupleMarkChange::Lock(locker), &control)
        .unwrap();
    assert_eq!(
        observer.read_mark(owner, location, &control).unwrap(),
        Some(mark)
    );
    let cancelled = StorageReadControl::with_limit(4 << 20);
    cancelled.cancellation().cancel();
    assert!(observer.read_mark(owner, location, &cancelled).is_err());
    assert!(SQLiteRecordStore::for_native(&observer, &control).is_err());
    writer.rollback_transaction().unwrap();
    observer
        .bind_native_records(VersionedSessionOptions::default())
        .unwrap();
    assert_eq!(
        observer.read_mark(owner, location, &control).unwrap(),
        Some(mark)
    );
    assert!(writer.read_mark(owner, location, &control).is_err());
}

#[test]
fn conversion_rejects_missing_or_misplaced_physical_tuple_directories() {
    use uqa_storage::encryption_key::AuxiliaryFile;
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    let create = |path: &std::path::Path| {
        let db = ManagedConnection::open(path).unwrap();
        crate::Catalog::open(db.clone()).unwrap();
        let owner = db
            .with(ManagedConnection::tuple_directory_owner)
            .unwrap()
            .unwrap();
        AuxiliaryFile::TupleHeaders(owner).path(path)
    };
    let headers = create(&source);
    let other_headers = create(&directory.path().join("other"));
    let reserved = directory.path().join("original-headers");
    std::fs::rename(&headers, &reserved).unwrap();
    let db = ManagedConnection::open(&source).unwrap();
    let control = StorageReadControl::with_limit(4 << 20);
    assert!(SQLiteRecordStore::for_native(&db, &control).is_err());
    assert!(!headers.exists());
    std::fs::copy(&other_headers, &headers).unwrap();
    assert!(SQLiteRecordStore::for_native(&db, &control).is_err());
    assert!(db
        .with(ManagedConnection::tuple_directory_owner)
        .unwrap()
        .is_some());
    std::fs::copy(&reserved, &headers).unwrap();
    db.bind_native_records(VersionedSessionOptions::default())
        .unwrap();
}

#[rstest::rstest]
#[case::native(true)]
#[case::key_value(false)]
fn tuple_marks_survive_undo_and_rows_keep_their_snapshot(#[case] native: bool) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("marks.db");
    let control = StorageReadControl::with_limit(4 << 20);
    let open = || {
        let connection = ManagedConnection::open(&path).unwrap();
        Arc::new(
            if native {
                SQLiteRecordStore::for_native(&connection, &control)
            } else {
                SQLiteRecordStore::for_key_value(&connection, &control)
            }
            .unwrap(),
        )
    };
    let table = DocumentIdNamespace {
        object: [3; 16],
        generation: [4; 16],
    };
    let first = TupleLocation::new(0, 1).unwrap();
    let second = TupleLocation::new(0, 2).unwrap();
    let locker = TupleXmax::single(NonZeroU32::new(501).unwrap(), MultiXactStatus::ForKeyShare);
    let mut members = BudgetedVec::new(control.memory());
    for (xid, status) in [
        (locker.raw(), MultiXactStatus::ForKeyShare),
        (NonZeroU32::new(502).unwrap(), MultiXactStatus::ForShare),
    ] {
        members.push(MultiXactMember { xid, status }).unwrap();
    }
    let members = MultiXactMembers::new(members, &control).unwrap();
    let retired = TupleMarkChange::Retire {
        xmax: locker,
        command: 0,
    };
    let final_mark = {
        let records = open();
        let layout = records.tuple_mark_record_layout();
        let writer =
            VersionedKeyValueStore::new(records.clone(), None, VersionedSessionOptions::default());
        let reader = writer.new_session();
        reader.begin_read_transaction().unwrap();
        let original = reader.read_view_revision().unwrap().unwrap();
        writer.begin_transaction().unwrap();
        writer.savepoint("before").unwrap();
        let key = layout.key(table, second, &control).unwrap();
        let value = layout
            .encode(table, second, retired.apply(None), &control)
            .unwrap();
        writer.put(&key, &value).unwrap();
        assert_eq!(reader.read_mark(table, first, &control).unwrap(), None);
        assert!(reader.change_mark(table, first, retired, &control).is_err());
        let cancelled = StorageReadControl::with_limit(4 << 20);
        cancelled.cancellation().cancel();
        assert!(writer
            .change_mark(table, first, retired, &cancelled)
            .is_err());
        assert_eq!(writer.read_mark(table, first, &control).unwrap(), None);
        assert_eq!(
            writer.change_mark(table, first, retired, &control).unwrap(),
            retired.apply(None)
        );
        assert_eq!(
            reader.read_mark(table, first, &control).unwrap(),
            Some(retired.apply(None))
        );
        assert_eq!(reader.read_mark(table, second, &control).unwrap(), None);
        assert_eq!(writer.get(&key).unwrap().as_deref(), Some(&*value));
        let first_key = layout.key(table, first, &control).unwrap();
        assert_eq!(reader.get(&first_key).unwrap(), None);
        writer.rollback_to_savepoint("before").unwrap();
        assert!(reader.create_multi_xact(&members, &control).is_err());
        let id = writer.create_multi_xact(&members, &control).unwrap();
        let group = TupleXmax::MultiXact(id);
        assert_eq!(
            reader
                .multi_xact_members(id, &control)
                .unwrap()
                .unwrap()
                .members(),
            members.members()
        );
        let after = writer
            .change_mark(table, first, TupleMarkChange::Lock(group), &control)
            .unwrap();
        assert_eq!(after.xmax, group);
        assert_eq!(after.retiring_command, Some(0));
        let peer = writer.new_session();
        let marked = peer.read_view_revision().unwrap().unwrap();
        assert!(!marked.same_committed_state(&original));
        assert!(marked.same_committed_catalog_state(&original, Some(&writer)));
        assert!(marked.same_committed_catalog_state(&original, Some(&peer)));
        assert!(marked.same_committed_catalog_state(&original, None));
        let stale = retired.apply(None);
        assert!(!peer
            .compare_exchange_mark(table, first, Some(stale), stale, &control)
            .unwrap());
        assert!(peer
            .compare_exchange_mark(table, first, Some(after), after, &control)
            .unwrap());
        assert!(reader
            .compare_exchange_mark(table, first, Some(after), after, &control)
            .is_err());
        writer.rollback_transaction().unwrap();
        assert_eq!(
            reader.read_mark(table, first, &control).unwrap(),
            Some(after)
        );
        assert_eq!(reader.get(&first_key).unwrap(), None);
        reader.rollback_transaction().unwrap();
        assert!(reader.get(&first_key).unwrap().is_some());
        // Both sessions observe the provider's logical revision across each other's tuple-only commits.
        peer.create_multi_xact(&members, &control).unwrap();
        let intervening = peer.read_view_revision().unwrap().unwrap();
        writer.create_multi_xact(&members, &control).unwrap();
        let latest = writer.read_view_revision().unwrap().unwrap();
        assert!(latest.same_committed_catalog_state(&intervening, Some(&writer)));
        assert!(latest.same_committed_catalog_state(&marked, None));
        // Even the same bytes written through the raw record API advance the logical revision.
        peer.put(&first_key, &peer.get(&first_key).unwrap().unwrap())
            .unwrap();
        writer.create_multi_xact(&members, &control).unwrap();
        let changed = writer.read_view_revision().unwrap().unwrap();
        assert!(!changed.same_committed_catalog_state(&latest, Some(&writer)));
        after
    };
    let reopened = VersionedKeyValueStore::new(open(), None, VersionedSessionOptions::default());
    let group = final_mark.xmax.raw();
    assert_eq!(
        reopened
            .multi_xact_members(group, &control)
            .unwrap()
            .unwrap()
            .members(),
        members.members()
    );
    assert!(reopened.create_multi_xact(&members, &control).unwrap() > group);
    assert_eq!(
        reopened.read_mark(table, first, &control).unwrap(),
        Some(final_mark)
    );
    assert_eq!(reopened.read_mark(table, second, &control).unwrap(), None);
    let replacement = DocumentIdNamespace {
        generation: [5; 16],
        ..table
    };
    let other_table = DocumentIdNamespace {
        object: [6; 16],
        ..table
    };
    assert_eq!(
        reopened.read_mark(replacement, first, &control).unwrap(),
        None
    );
    assert_eq!(
        reopened.read_mark(other_table, first, &control).unwrap(),
        None
    );
}
