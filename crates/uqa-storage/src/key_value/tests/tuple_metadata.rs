//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::collections::BTreeMap;
use std::sync::Arc;

use uqa_core::Value;

use super::super::codec::{document_key, encode_value, single_str_key};
use super::super::{
    KeyValueCatalog, KeyValueDocumentStore, DOCUMENT_VALUE_V1_PREFIX, DOCUMENT_VALUE_V2_PREFIX,
    TAG_METADATA,
};
use super::store;
use crate::catalog::{CatalogFacade, TableSchema};
use crate::document_store::DocumentStore;
use crate::{DocumentMetadata, StoredDocument};

#[test]
fn key_value_document_store_round_trips_tuple_metadata_outside_user_fields() {
    let store = store();
    let mut docs = KeyValueDocumentStore::new(Arc::clone(&store), "articles");
    docs.put_stored(
        9,
        StoredDocument::with_metadata(
            BTreeMap::from([
                ("title".into(), Value::Str("Rust".into())),
                ("missing".into(), Value::Null),
            ]),
            DocumentMetadata::with_tuple_xmin(41),
        ),
    )
    .unwrap();

    let stored = docs.get_stored(9).unwrap().unwrap();
    assert_eq!(stored.metadata().tuple_xmin(), Some(41));
    assert_eq!(
        stored.fields(),
        &BTreeMap::from([("title".into(), Value::Str("Rust".into()))])
    );
    assert!(!stored.fields().contains_key("\0uqa.system.xmin"));
    docs.put(
        9,
        BTreeMap::from([("title".into(), Value::Str("Engine".into()))]),
    )
    .unwrap();
    assert_eq!(
        docs.get_stored(9).unwrap().unwrap().metadata().tuple_xmin(),
        Some(41)
    );
}

#[test]
fn key_value_document_migration_separates_xmin_and_preserves_user_collisions() {
    let store = store();
    let catalog = KeyValueCatalog::new(Arc::clone(&store));
    catalog.save_schema("public").unwrap();
    catalog
        .save_table(&TableSchema {
            relation: crate::catalog::RelationIdentity::new("public", "system_xmin"),
            security: crate::RelationSecurityRow::legacy("uqa"),
            object_id: [1; 16],
            storage_generation: [2; 16],
            analyzer_json: "{}".into(),
            fts_fields: Vec::new(),
            vector_fields: Vec::new(),
            columns_json: r#"[{"name":"value"}]"#.into(),
            constraints_json: String::new(),
        })
        .unwrap();
    catalog
        .save_table(&TableSchema {
            relation: crate::catalog::RelationIdentity::new("public", "user_xmin"),
            security: crate::RelationSecurityRow::legacy("uqa"),
            object_id: [3; 16],
            storage_generation: [4; 16],
            analyzer_json: "{}".into(),
            fts_fields: Vec::new(),
            vector_fields: Vec::new(),
            columns_json: r#"[{"name":"xmin"}]"#.into(),
            constraints_json: String::new(),
        })
        .unwrap();
    catalog
        .save_table(&TableSchema {
            relation: crate::catalog::RelationIdentity::new("public", "schemaless_user_xmin"),
            security: crate::RelationSecurityRow::legacy("uqa"),
            object_id: [5; 16],
            storage_generation: [6; 16],
            analyzer_json: "{}".into(),
            fts_fields: Vec::new(),
            vector_fields: Vec::new(),
            columns_json: "[]".into(),
            constraints_json: String::new(),
        })
        .unwrap();
    for (table, xmin, user_marker) in [
        ("public.system_xmin", 51, false),
        ("public.user_xmin", 52, false),
        ("public.schemaless_user_xmin", 53, true),
    ] {
        let mut document: crate::document_store::Document = BTreeMap::from([
            ("\0uqa.system.xmin".into(), Value::Int(xmin)),
            ("xmin".into(), Value::Int(xmin)),
        ]);
        if user_marker {
            document.insert("\0uqa.user.xmin".into(), Value::Bool(true));
        }
        let mut encoded = DOCUMENT_VALUE_V1_PREFIX.to_vec();
        encoded.extend(encode_value(&document).unwrap());
        store
            .put(&document_key(table, 1).unwrap(), &encoded)
            .unwrap();
    }

    KeyValueDocumentStore::migrate_legacy_storage(store.as_ref()).unwrap();

    let system = KeyValueDocumentStore::new(Arc::clone(&store), "public.system_xmin")
        .get_stored(1)
        .unwrap()
        .unwrap();
    assert!(system.fields().is_empty());
    assert_eq!(system.metadata().tuple_xmin(), Some(51));
    let user = KeyValueDocumentStore::new(Arc::clone(&store), "public.user_xmin")
        .get_stored(1)
        .unwrap()
        .unwrap();
    assert_eq!(user.fields().get("xmin"), Some(&Value::Int(52)));
    assert_eq!(user.metadata().tuple_xmin(), Some(52));
    let schemaless_user =
        KeyValueDocumentStore::new(Arc::clone(&store), "public.schemaless_user_xmin")
            .get_stored(1)
            .unwrap()
            .unwrap();
    assert_eq!(schemaless_user.fields().get("xmin"), Some(&Value::Int(53)));
    assert_eq!(schemaless_user.metadata().tuple_xmin(), Some(53));
    for table in [
        "public.system_xmin",
        "public.user_xmin",
        "public.schemaless_user_xmin",
    ] {
        assert!(store
            .get(&document_key(table, 1).unwrap())
            .unwrap()
            .unwrap()
            .starts_with(DOCUMENT_VALUE_V2_PREFIX));
    }
}

#[test]
fn key_value_document_migration_rolls_back_every_record_on_invalid_metadata() {
    let store = store();
    for (doc_id, xmin) in [(1, Value::Int(61)), (2, Value::Str("invalid".into()))] {
        let document: crate::document_store::Document = BTreeMap::from([
            ("\0uqa.system.xmin".into(), xmin.clone()),
            ("xmin".into(), xmin),
        ]);
        let mut encoded = DOCUMENT_VALUE_V1_PREFIX.to_vec();
        encoded.extend(encode_value(&document).unwrap());
        store
            .put(
                &document_key("public.invalid_xmin", doc_id).unwrap(),
                &encoded,
            )
            .unwrap();
    }

    let error = KeyValueDocumentStore::migrate_legacy_storage(store.as_ref()).unwrap_err();
    assert!(error
        .to_string()
        .contains("legacy tuple xmin is not an integer"));
    for doc_id in [1, 2] {
        assert!(store
            .get(&document_key("public.invalid_xmin", doc_id).unwrap())
            .unwrap()
            .unwrap()
            .starts_with(DOCUMENT_VALUE_V1_PREFIX));
    }
    assert!(store
        .get(&single_str_key(TAG_METADATA, "document_storage_format").unwrap())
        .unwrap()
        .is_none());
    assert!(!store.in_transaction());
}

#[test]
fn location_migration_reuses_v2_bodies_and_preserves_positioned_records() {
    use crate::document_store::{TupleLocation, TupleLocationMigration, TupleMigrationRead};
    use crate::read_control::StorageReadControl;
    use crate::StorageBackendError;

    for read in [
        TupleMigrationRead::Controlled,
        TupleMigrationRead::Serialized,
    ] {
        let store = store();
        let mut docs = KeyValueDocumentStore::new(Arc::clone(&store), "articles");
        let first = document_key("articles", 1).unwrap();
        let second = document_key("articles", 2).unwrap();
        let header = DocumentMetadata::with_tuple_xmin(42).with_tuple_command_id(7);
        let located = DocumentMetadata::with_tuple_xmin(43)
            .with_tuple_command_id(8)
            .with_tuple_location(TupleLocation::new(3, 9).unwrap())
            .with_index_root_offset(4)
            .unwrap();
        let fields = BTreeMap::from([("title".into(), Value::Str("abcd".repeat(8192)))]);
        docs.put_stored(1, StoredDocument::with_metadata(fields.clone(), header))
            .unwrap();
        docs.put_stored(2, StoredDocument::with_metadata(BTreeMap::new(), located))
            .unwrap();
        let mut original = store.get(&first).unwrap().unwrap();
        // Whitespace distinguishes byte preservation from a round trip through the field codec.
        original.extend_from_slice(b"  ");
        store.put(&first, &original).unwrap();
        let body = original.strip_prefix(DOCUMENT_VALUE_V2_PREFIX).unwrap();
        let unchanged = store.get(&second).unwrap().unwrap();

        let small = StorageReadControl::with_limit(4096);
        let control = StorageReadControl::with_limit(128 << 10);
        let next = TupleLocation::new(3, 10).unwrap();
        for rollback in [true, false] {
            store.begin_transaction().unwrap();
            let mut migration = TupleLocationMigration::new([5; 16], read, &small);
            // Inspecting the unplaced header fits even when its replacement does not.
            let unplaced = docs
                .migrate_tuple_location(1, read, None, &small)
                .unwrap()
                .unwrap();
            assert_eq!(unplaced.location, None);
            assert_eq!(
                docs.read_tuple_metadata(1, read, &small).unwrap(),
                Some(header)
            );
            assert_eq!(
                docs.read_tuple_metadata(2, read, &small).unwrap(),
                Some(located)
            );
            assert_eq!(docs.read_tuple_metadata(3, read, &small).unwrap(), None);
            let mut creators = Vec::new();
            assert_eq!(
                read.visit_creators(&docs, None, &small, |xid| creators.push(xid))
                    .unwrap(),
                Some(2)
            );
            assert_eq!(
                creators,
                [header.tuple_xmin().unwrap(), located.tuple_xmin().unwrap()]
            );
            let failure = loop {
                match migration.advance(&mut docs, &small) {
                    Ok(false) => {}
                    Ok(true) => panic!("the replacement exceeded the migration allowance"),
                    Err(error) => break error,
                }
            };
            assert!(matches!(failure, StorageBackendError::Memory(_)));
            assert_eq!(store.get(&first).unwrap().unwrap(), original);
            while !migration.advance(&mut docs, &control).unwrap() {}
            assert_eq!(migration.completed_maximum(), Some(next));
            assert_eq!(
                docs.read_tuple_metadata(1, read, &small).unwrap(),
                Some(header.with_tuple_location(next))
            );
            assert!(store.get(&first).unwrap().unwrap().ends_with(body));
            assert_eq!(store.get(&second).unwrap().unwrap(), unchanged);
            let row = docs.get_stored(1).unwrap().unwrap();
            assert_eq!(row.metadata(), header.with_tuple_location(next));
            assert_eq!(row.fields(), &fields);
            if rollback {
                store.rollback_transaction().unwrap();
                assert_eq!(store.get(&first).unwrap().unwrap(), original);
            } else {
                store.commit_transaction().unwrap();
                assert_eq!(docs.get_metadata(2).unwrap(), Some(located));
            }
        }
    }
}

#[test]
fn location_migration_keeps_legacy_metadata_conversion() {
    use crate::document_store::{TupleLocationMigration, TupleMigrationRead};
    use crate::read_control::StorageReadControl;

    let store = store();
    let mut docs = KeyValueDocumentStore::new(Arc::clone(&store), "articles");
    let mut bytes = DOCUMENT_VALUE_V1_PREFIX.to_vec();
    bytes.extend(encode_value(&BTreeMap::from([("\0uqa.system.xmin", Value::Int(23))])).unwrap());
    store
        .put(&document_key("articles", 1).unwrap(), &bytes)
        .unwrap();
    let control = StorageReadControl::with_limit(64 << 10);
    let mut migration =
        TupleLocationMigration::new([9; 16], TupleMigrationRead::Controlled, &control);
    while !migration.advance(&mut docs, &control).unwrap() {}
    let row = docs.get_stored(1).unwrap().unwrap();
    assert_eq!(row.metadata().tuple_xmin(), Some(23));
    assert!(row.metadata().tuple_location().is_some());
    assert!(row.fields().is_empty());
}
