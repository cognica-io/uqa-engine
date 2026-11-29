//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn equal_counts_with_different_document_and_posting_identities_decline() {
    let (connection, index) = fixture(&[(1, Value::Int(3))]);
    connection
        .bind_native_records(VersionedSessionOptions::default())
        .unwrap();
    connection.begin_transaction().unwrap();
    let mut documents = SQLiteDocumentStore::new(connection.clone(), "items");
    let fields = [("key".into(), Value::Int(3))].into();
    let selected = || {
        index
            .probe_equal("items", &"key".into(), &Value::Int(3))
            .unwrap()
    };
    documents
        .put(2, [("payload".into(), Value::Int(2))].into())
        .unwrap();
    documents
        .put(3, [("payload".into(), Value::Int(3))].into())
        .unwrap();
    index.apply_write("items", 3, Some(&fields)).unwrap();
    // Exercise a partially staged native write below the document store's ordinary posting cascade.
    connection
        .with_native_write(|snapshot, batch| {
            let owner = snapshot.table_owner("items")?.unwrap();
            snapshot.delete_prefix(
                batch,
                crate::mvcc::native::NativeRecordFamily::Documents,
                owner,
                &[ValueRef::Integer(3)],
            )
        })
        .unwrap()
        .unwrap();
    assert!(!index
        .visit_equal("items", &"key".into(), &Value::Int(3), &mut |_| panic!(
            "partial result"
        ))
        .unwrap());
    connection.savepoint("sparse").unwrap();
    documents
        .put(3, [("payload".into(), Value::Int(3))].into())
        .unwrap();
    assert_eq!(selected(), None);
    index.apply_write("items", 2, Some(&fields)).unwrap();
    assert_eq!(selected(), Some(vec![1, 2, 3]));
    connection.rollback_to_savepoint("sparse").unwrap();
    assert_eq!(selected(), None);
    index.apply_write("items", 3, None).unwrap();
    documents.delete(2).unwrap();
    assert_eq!(selected(), Some(vec![1]));
    connection.rollback_transaction().unwrap();
}

#[test]
fn private_equality_buckets_survive_key_changes_and_savepoint_undo() {
    let (connection, index) = fixture(&[(7, Value::Int(9)), (15, Value::Int(0))]);
    connection
        .bind_native_records(VersionedSessionOptions::default())
        .unwrap();
    connection.begin_transaction().unwrap();
    let mut documents = SQLiteDocumentStore::new(connection.clone(), "items");
    let assign = |id, value| {
        index
            .apply_write("items", id, Some(&[("key".into(), value)].into()))
            .unwrap();
    };
    let selected = || {
        index
            .probe_equal("items", &"key".into(), &Value::Int(9))
            .unwrap()
    };
    for id in [11, 18, 5] {
        documents
            .put(id, [("payload".into(), Value::Null)].into())
            .unwrap();
        assign(id, Value::Int(9));
    }
    assert_eq!(selected(), Some(vec![5, 7, 11, 18]));
    let mut first = Vec::new();
    assert!(index
        .visit_equal("items", &"key".into(), &Value::Int(9), &mut |id| {
            first.push(id);
            false
        })
        .unwrap());
    assert_eq!(first, [5]);
    let retained = connection.native_snapshot().unwrap().unwrap();
    let key = IndexProbe::equal(&Value::Int(9), &retained.control)
        .unwrap()
        .unwrap();
    connection.savepoint("all_keys").unwrap();
    assign(11, Value::Int(3));
    assign(5, Value::Int(3));
    assert_eq!(selected(), Some(vec![7, 18]));
    assign(18, Value::Int(3));
    assign(7, Value::Int(3));
    assert_eq!(selected(), Some(vec![]));
    assert_eq!(
        crate::btree_index::native::probe(&retained, "items", &"key".into(), &key).unwrap(),
        Some(vec![5, 7, 11, 18])
    );
    assign(5, Value::Int(9));
    assign(7, Value::Int(9));
    assign(15, Value::FixedChar("unsupported".into()));
    assert_eq!(selected(), None);
    assign(15, Value::Null);
    assert_eq!(selected(), Some(vec![5, 7]));
    connection.rollback_to_savepoint("all_keys").unwrap();
    assert_eq!(selected(), Some(vec![5, 7, 11, 18]));
    connection.rollback_transaction().unwrap();
    let mut observed = Vec::new();
    let cancelled =
        crate::btree_index::native::visit(&retained, "items", &"key".into(), &key, &mut |id| {
            observed.push(id);
            retained.control.cancellation().cancel();
            true
        })
        .unwrap_err();
    assert!(cancelled.to_string().contains("cancel"), "{cancelled}");
    assert_eq!(observed, [5]);
}
