//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::mvcc::native::{NativeRecordFamily, NativeRecordIdentity};
use rusqlite::types::ValueRef;
use uqa_storage::{
    document_store::{TupleLocationMigration, TupleMigrationRead},
    mvcc::VersionedSessionOptions,
    read_control::StorageReadControl,
    TupleLocation,
};

#[test]
fn location_migration_preserves_large_blobs_and_existing_addresses() {
    for native in [false, true] {
        let mut store = store();
        if native {
            store
                .conn
                .bind_native_records(VersionedSessionOptions::default())
                .unwrap();
        }
        let header = DocumentMetadata::with_tuple_xmin(42).with_tuple_command_id(3);
        let located = header
            .with_tuple_location(TupleLocation::new(7, 4).unwrap())
            .with_index_root_offset(2)
            .unwrap();
        let fields = doc([("bytes", Value::Bytes(vec![17; 256 << 10]))]);
        store
            .put_stored(1, StoredDocument::with_metadata(fields.clone(), header))
            .unwrap();
        store
            .put_stored(2, StoredDocument::with_metadata(Document::new(), located))
            .unwrap();

        let blob_version = |store: &SQLiteDocumentStore| {
            let snapshot = store.conn.native_snapshot().unwrap()?;
            let owner = snapshot.table_owner(&store.table).unwrap().unwrap();
            let key = NativeRecordIdentity::new(NativeRecordFamily::DocumentBlobs, owner)
                .unwrap()
                .encode_key(
                    &[ValueRef::Integer(1), ValueRef::Text(b"bytes")],
                    &snapshot.control,
                )
                .unwrap();
            Some(
                snapshot
                    .view
                    .record_revision(snapshot.history, &key, &snapshot.control)
                    .unwrap()
                    .unwrap(),
            )
        };
        let version = blob_version(&store);
        assert_eq!(version.is_some(), native);
        let control = StorageReadControl::with_limit(64 << 10);
        assert!(store.get_stored_many_controlled(&[1], &control).is_err());
        let read = if native {
            TupleMigrationRead::Controlled
        } else {
            TupleMigrationRead::Serialized
        };
        let next = TupleLocation::new(7, 5).unwrap();
        for rollback in [true, false] {
            store.conn.begin_transaction().unwrap();
            let mut migration = TupleLocationMigration::new([1; 16], read, &control);
            while !migration.advance(&mut store, &control).unwrap() {}
            assert_eq!(migration.completed_maximum(), Some(next));
            assert_eq!(
                store.get_metadata(1).unwrap(),
                Some(header.with_tuple_location(next))
            );
            assert_eq!(store.get_metadata(2).unwrap(), Some(located));
            if rollback {
                store.conn.rollback_transaction().unwrap();
                assert_eq!(store.get_metadata(1).unwrap(), Some(header));
            } else {
                store.conn.commit_transaction().unwrap();
                assert_eq!(
                    store.get_metadata(1).unwrap(),
                    Some(header.with_tuple_location(next))
                );
            }
            assert_eq!(blob_version(&store), version);
            assert_eq!(store.get(1).unwrap().as_ref(), Some(&fields));
        }
    }
}
