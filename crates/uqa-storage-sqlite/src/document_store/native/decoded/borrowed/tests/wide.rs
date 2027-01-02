//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{fixture, scan, scan_reading, BTreeMap, DocumentStore, StorageBackendError, Value};

fn document(value: i64) -> BTreeMap<String, Value> {
    BTreeMap::from([
        ("body".into(), Value::Str("한글\\\"".repeat(1 << 15))),
        ("bytes".into(), Value::Bytes(vec![value as u8; 64])),
        (
            "name".into(),
            Value::Str(format!("{}-{value}", "雪\n".repeat(40))),
        ),
        ("state".into(), Value::Str("done".into())),
        ("value".into(), Value::Int(value)),
    ])
}

#[test]
fn a_cold_projection_admits_the_directory_and_only_requested_external_intervals() {
    let mut store = fixture();
    store.conn.begin_transaction().unwrap();
    for id in 1..=8 {
        store.put(id, document(id as i64)).unwrap();
    }
    store.conn.commit_transaction().unwrap();
    let snapshot = store.snapshot().unwrap();
    let control = store.conn.retention_control().unwrap();
    let retained = control.memory().used();
    let _hold = control
        .memory()
        .reserve(control.memory().limit() - retained - 65536)
        .unwrap();
    let baseline = control.memory().used();
    let (selected, reads) = scan_reading(
        &store,
        snapshot.as_ref(),
        None,
        8,
        &["state", "missing", "state"],
    );
    assert!(reads.contains("_document_field_spans"), "{reads:?}");
    assert_eq!(selected.len(), 8);
    for (_, row) in selected {
        assert_eq!(
            row,
            [
                Value::Str("done".into()),
                Value::Null,
                Value::Str("done".into())
            ]
        );
    }
    let ids: Vec<_> = (1..=8).collect();
    let mut seen = Vec::new();
    snapshot
        .for_each_fields_multi_borrowed(
            &ids,
            &["name", "value", "name"],
            &mut |id, present, values| {
                assert!(present);
                assert_eq!(
                    values[0],
                    &Value::Str(format!("{}-{id}", "雪\n".repeat(40)))
                );
                assert_eq!(values[1], &Value::Int(id as i64));
                assert!(std::ptr::eq(values[0], values[2]));
                seen.push(id);
                true
            },
        )
        .unwrap();
    assert_eq!(seen, ids);
    assert_eq!(
        scan(snapshot.as_ref(), Some(5), 1, &["bytes"]),
        [(6, vec![Value::Bytes(vec![6; 64])])]
    );
    assert_eq!(control.memory().used(), baseline);
    assert!(matches!(
        snapshot.for_each_next_fields_borrowed(None, 1, &["body"], &mut |_, _| panic!(
            "body exceeds allowance"
        )),
        Err(StorageBackendError::Memory(_))
    ));
    assert_eq!(control.memory().used(), baseline);
}

#[test]
fn directories_follow_replacement_deletion_and_captured_undo_boundaries() {
    let mut store = fixture();
    for id in 1..=3 {
        store.put(id, document(id as i64)).unwrap();
    }
    let original = store.snapshot().unwrap();
    store.conn.begin_transaction().unwrap();
    store.put(1, document(10)).unwrap();
    store.delete(2).unwrap();
    store.put(4, document(40)).unwrap();
    let private = store.snapshot().unwrap();
    store.conn.rollback_transaction().unwrap();
    store.conn.begin_transaction().unwrap();
    store.put(1, document(11)).unwrap();
    store
        .put(2, [("value".into(), Value::Int(22))].into())
        .unwrap();
    store.delete(3).unwrap();
    store.put(4, document(44)).unwrap();
    store.conn.commit_transaction().unwrap();
    let current = store.snapshot().unwrap();
    for (view, expected) in [
        (original, [(1, 1), (2, 2), (3, 3)]),
        (private, [(1, 10), (3, 3), (4, 40)]),
        (current, [(1, 11), (2, 22), (4, 44)]),
    ] {
        let rows = scan(view.as_ref(), None, 4, &["value", "name", "bytes"]);
        assert_eq!(
            rows,
            expected.map(|(id, value)| {
                if value == 22 {
                    (id, vec![Value::Int(value), Value::Null, Value::Null])
                } else {
                    (
                        id,
                        vec![
                            Value::Int(value),
                            Value::Str(format!("{}-{value}", "雪\n".repeat(40))),
                            Value::Bytes(vec![value as u8; 64]),
                        ],
                    )
                }
            })
        );
    }
    store
        .conn
        .with_physical(|sqlite| {
            let ids: String = sqlite.query_row(
                "SELECT group_concat(doc_id, ',' ORDER BY doc_id) FROM _document_field_spans",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(ids, "1,4");
            assert!(sqlite
                .execute("DELETE FROM _document_field_spans", [])
                .is_err());
            Ok(())
        })
        .unwrap();
}
