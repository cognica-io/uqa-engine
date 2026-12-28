//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::document_store::{TupleLocation, TupleLocationMigration, TupleMigrationRead};

#[test]
fn location_migration_shares_native_values_with_the_pinned_predecessor() {
    let mut store = MemoryDocumentStore::new();
    let header = DocumentMetadata::with_tuple_xmin(42).with_tuple_command_id(7);
    let existing = header.with_tuple_location(TupleLocation::new(5, 2).unwrap());
    let fields = doc([("payload", Value::Bytes(vec![5; 256 << 10]))]);
    store
        .put_stored(1, StoredDocument::with_metadata(fields, header))
        .unwrap();
    store
        .put_stored(2, StoredDocument::with_metadata(Document::new(), existing))
        .unwrap();
    let snapshot = store.shared_snapshot();
    let control = StorageReadControl::with_limit(64 << 10);
    assert!(store.get_stored_many_controlled(&[1], &control).is_err());
    let mut migration =
        TupleLocationMigration::new([7; 16], TupleMigrationRead::Controlled, &control);
    while !migration.advance(&mut store, &control).unwrap() {}
    let next = TupleLocation::new(5, 3).unwrap();
    assert_eq!(migration.completed_maximum(), Some(next));
    assert_eq!(
        store.get_metadata(1).unwrap(),
        Some(header.with_tuple_location(next))
    );
    assert_eq!(store.get_metadata(2).unwrap(), Some(existing));
    assert_eq!(snapshot.get_metadata(1).unwrap(), Some(header));
    assert_eq!(
        store.state.documents.get(1).unwrap().values.as_ptr(),
        snapshot.state.documents.get(1).unwrap().values.as_ptr()
    );
    assert!(!store.ids_follow_tuple_order());
}
