//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn index_build_conflicts_follow_the_restored_input(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE staged (k int);
                    INSERT INTO staged VALUES (5),(4),(2),(3),(4),(2),(5);",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE staged SET k=7 WHERE k=2;
                    DELETE FROM staged WHERE k=5;
                    INSERT INTO staged VALUES (3), (1);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let error = db
                .sql("CREATE UNIQUE INDEX checked ON staged(k)", &[])
                .expect_err("keys repeat");
            assert_eq!(error.sqlstate(), Some("23505"));
            let remaining = db
                .sql(
                    "SELECT indexname FROM pg_indexes WHERE tablename='staged'",
                    &[],
                )
                .unwrap();
            assert!(remaining.rows.is_empty());
            error.detail().unwrap().to_owned()
        },
    );
    assert_eq!(initial, "Key (k)=(2) is duplicated.");
    assert_ne!(initial, changed);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn heap_positions_follow_replaced_and_surviving_rows(#[case] provider: Provider) {
    use uqa_core::Value;
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE heap_keys(id integer PRIMARY KEY, qty integer);
                 INSERT INTO heap_keys VALUES (3,30),(1,10),(8,80),(7,70),(9,90);",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN; UPDATE heap_keys SET qty=-1 WHERE id=8; ROLLBACK;
                 UPDATE heap_keys SET id=id+2 WHERE qty < 50;
                 DELETE FROM heap_keys WHERE id=7;
                 UPDATE heap_keys SET qty=81 WHERE id=8;
                 UPDATE heap_keys SET qty=82 WHERE id=8;
                 INSERT INTO heap_keys VALUES (2,20);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let scan = |query| {
                db.sql(query, &[])
                    .unwrap()
                    .rows
                    .into_iter()
                    .map(|row| (row["id"].clone(), row["qty"].clone()))
                    .collect::<Vec<_>>()
            };
            let heap = scan("SELECT id,qty FROM heap_keys");
            let indexed = scan("SELECT id,qty FROM heap_keys WHERE id>0");
            let prefix = "SELECT id,qty FROM heap_keys WHERE id>0 OFFSET 1 LIMIT 2";
            let long = "SELECT id,qty FROM heap_keys WHERE id>0 LIMIT 1000";
            let ordered = "SELECT id,qty FROM heap_keys WHERE id>0 ORDER BY id LIMIT 2";
            let check = |query, expected: &[&str]| {
                let plan = super::explain_access::scan(db, query);
                assert_eq!(
                    plan.get(..expected.len()).unwrap(),
                    expected,
                    "{query}\n{plan:?}"
                );
            };
            check(
                prefix,
                &[
                    "Limit",
                    "  ->  Seq Scan on heap_keys",
                    "        Filter: (id > 0)",
                ],
            );
            check(
                long,
                &[
                    "Limit",
                    "  ->  Bitmap Heap Scan on heap_keys",
                    "        Recheck Cond: (id > 0)",
                    "        ->  Bitmap Index Scan on heap_keys_pkey",
                    "              Index Cond: (id > 0)",
                ],
            );
            check(
                ordered,
                &[
                    "Limit",
                    "  ->  Index Scan using heap_keys_pkey on heap_keys",
                    "        Index Cond: (id > 0)",
                ],
            );
            assert_eq!(scan(prefix), heap[1..3]);
            assert_eq!(scan(long), indexed);
            let mut sorted = heap.clone();
            sorted.sort_by_key(|(id, _)| match id {
                Value::Int(n) => *n,
                _ => panic!("expected integer key"),
            });
            assert_eq!(scan(ordered), sorted[..2]);
            (heap, indexed)
        },
    );
    let pair = |(id, qty)| (Value::Int(id), Value::Int(qty));
    assert_eq!(
        initial.0,
        [(3, 30), (1, 10), (8, 80), (7, 70), (9, 90)].map(pair)
    );
    assert_eq!(initial.1, initial.0);
    assert_eq!(
        changed.0,
        [(9, 90), (5, 30), (3, 10), (8, 82), (2, 20)].map(pair)
    );
    assert_eq!(
        changed.1,
        [(8, 82), (9, 90), (5, 30), (3, 10), (2, 20)].map(pair)
    );
}
