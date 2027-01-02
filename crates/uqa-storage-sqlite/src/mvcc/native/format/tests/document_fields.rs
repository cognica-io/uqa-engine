//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::mvcc::native::tests::{materialization::with, namespace_upgrade::preserved};
use crate::SQLiteDocumentStore;
use uqa_core::Value;
use uqa_storage::DocumentStore;

#[test]
fn upgrading_document_fields_is_atomic_and_retains_only_validated_intervals() {
    let connection = ManagedConnection::open_in_memory().unwrap();
    Catalog::open(connection.clone()).unwrap();
    let mut store = SQLiteDocumentStore::new(connection.clone(), "docs");
    store
        .put(
            1,
            [
                ("body".into(), Value::Str("x".repeat(16384))),
                ("id".into(), Value::Int(17)),
            ]
            .into(),
        )
        .unwrap();
    store
        .put(2, [("id".into(), Value::Int(18))].into())
        .unwrap();
    let control = StorageReadControl::with_limit(1 << 22);
    let records = SQLiteRecordStore::for_native(&connection, &control).unwrap();
    let namespace = records.native_namespace().unwrap();
    let count = |sqlite: &Connection| {
        sqlite.query_row("SELECT count(*) FROM _document_field_spans", [], |row| {
            row.get::<_, i64>(0)
        })
    };
    with(&connection, |sqlite| {
        assert_eq!(count(sqlite)?, 1);
        let _permit = schema::WritePermit::acquire(sqlite)?;
        let tx = schema::begin(sqlite)?;
        tx.execute_batch("DROP TRIGGER _document_field_spans_replace; DROP TRIGGER _document_field_spans_remove; DROP TABLE _document_field_spans; DROP TABLE _uqa_mvcc_native_format")?;
        tx.execute_batch(&format_definition(VECTOR_SUMS_VERSION))?;
        tx.execute(
            "INSERT INTO _uqa_mvcc_native_format VALUES(1,?1,?2,?3)",
            params![
                VECTOR_SUMS_VERSION,
                NATIVE_CATALOG_VERSION,
                namespace.as_bytes().as_slice()
            ],
        )?;
        for action in ["INSERT", "UPDATE", "DELETE"] {
            tx.execute_batch(&schema::trigger(FORMAT_TABLE, action).1)?;
        }
        tx.commit()?;
        validate_format(sqlite, VECTOR_SUMS_VERSION)?;
        Ok(())
    });
    let before = preserved(&connection);
    with(&connection, |sqlite| {
        let _permit = schema::WritePermit::acquire(sqlite)?;
        let tx = schema::begin(sqlite)?;
        let upgraded = initialize_in(&tx, &control)?;
        assert_eq!(upgraded.namespace.0, namespace);
        assert_eq!(count(&tx)?, 1);
        drop(tx);
        validate_format(sqlite, VECTOR_SUMS_VERSION)?;
        assert!(count(sqlite).is_err());
        Ok(())
    });
    assert_eq!(before, preserved(&connection));
    SQLiteRecordStore::for_native(&connection, &control).unwrap();
    assert_eq!(before, preserved(&connection));
    with(&connection, |sqlite| {
        validate_format(sqlite, CURRENT_VERSION)?;
        assert_eq!(count(sqlite)?, 1);
        let _permit = schema::WritePermit::acquire(sqlite)?;
        let tx = schema::begin(sqlite)?;
        tx.execute_batch("DROP TRIGGER _document_field_spans_remove")?;
        assert!(validate_format(&tx, CURRENT_VERSION).is_err());
        Ok(())
    });
}
