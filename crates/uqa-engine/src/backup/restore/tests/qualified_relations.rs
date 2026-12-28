//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn stored_queries_preserve_same_named_relations_across_snapshots(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE SCHEMA stock;
                    CREATE SCHEMA sales;
                    CREATE TABLE stock.items (id integer, qty integer);
                    CREATE TABLE sales.items (id integer, qty integer);
                    INSERT INTO stock.items VALUES (1,10),(2,20),(3,30);
                    INSERT INTO sales.items VALUES (1,1),(2,2),(3,3);
                    CREATE VIEW available AS
                    SELECT stock.items.id, stock.items.qty - sales.items.qty AS qty
                    FROM stock.items JOIN sales.items ON stock.items.id = sales.items.id;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE stock.items SET qty=25 WHERE id=2;
                    DELETE FROM sales.items WHERE id=3;
                    INSERT INTO stock.items VALUES (4,40);
                    INSERT INTO sales.items VALUES (4,5);",
                &[],
            )
            .unwrap();
        },
        |db| {
            let from_view = db
                .sql("SELECT id,qty FROM available ORDER BY id", &[])
                .unwrap();
            let direct = db
                .sql(
                    "SELECT stock.items.id, stock.items.qty - sales.items.qty AS qty
                               FROM stock.items JOIN sales.items USING(id) ORDER BY 1",
                    &[],
                )
                .unwrap();
            assert_eq!(from_view.rows, direct.rows);
            let locked = db
                .sql(
                    "SELECT stock.items.id, stock.items.qty - sales.items.qty AS qty
                     FROM stock.items JOIN sales.items USING(id) ORDER BY 1 FOR UPDATE OF items",
                    &[],
                )
                .unwrap();
            assert_eq!(locked.rows, direct.rows);
            let ambiguous = db
                .sql("SELECT items.id FROM stock.items, sales.items", &[])
                .unwrap_err();
            assert_eq!(ambiguous.sqlstate(), Some("42P09"));
            from_view.rows
        },
    );
    for (rows, expected) in [
        (before, [(1, 9), (2, 18), (3, 27)]),
        (after, [(1, 9), (2, 23), (4, 35)]),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, qty)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["qty"], Value::Int(qty));
        }
    }
}
