//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_keys_recheck_at_statement_end_and_on_mode_change(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE swaps (id int CONSTRAINT swaps_id PRIMARY KEY DEFERRABLE, code int CONSTRAINT swaps_code UNIQUE INITIALLY DEFERRED, old_key int UNIQUE DEFERRABLE);
                 INSERT INTO swaps VALUES (1,10,4),(2,20,5);
                 CREATE UNIQUE INDEX pending ON swaps (id, code);",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE swaps DROP CONSTRAINT swaps_old_key_key;
                 ALTER TABLE swaps ADD CONSTRAINT swaps_pair UNIQUE USING INDEX pending DEFERRABLE;
                 ALTER TABLE swaps RENAME CONSTRAINT swaps_code TO renamed_code;
                 UPDATE swaps SET id=3-id,code=30-code;",
                &[],
            )
            .unwrap();
        },
        |db| {
            let keys = db
                .sql(
                    "SELECT c.conname::text, c.condeferrable, c.condeferred, i.indimmediate
                 FROM pg_constraint c JOIN pg_index i ON i.indexrelid=c.conindid
                 WHERE c.conrelid='swaps'::regclass ORDER BY 1",
                    &[],
                )
                .unwrap();
            let values = db
                .sql("SELECT id,code,old_key FROM swaps ORDER BY id", &[])
                .unwrap();
            db.sql("BEGIN", &[]).unwrap();
            db.sql("UPDATE swaps SET id=3-id", &[]).unwrap();
            db.sql("UPDATE swaps SET code=10", &[]).unwrap();
            let failed = db.sql("SET CONSTRAINTS ALL IMMEDIATE", &[]).unwrap_err();
            assert_eq!(failed.sqlstate(), Some("23505"));
            db.sql("ROLLBACK", &[]).unwrap();
            let failed = db.sql("UPDATE swaps SET id=1", &[]).unwrap_err();
            assert_eq!(failed.sqlstate(), Some("23505"));
            (keys.rows, values.rows)
        },
    );
    for keys in [&before.0, &after.0] {
        assert_eq!(keys.len(), 3);
        assert!(keys
            .iter()
            .all(|key| key["condeferrable"] == Value::Bool(true)
                && key["indimmediate"] == Value::Bool(false)));
        assert_eq!(
            keys.iter()
                .filter(|key| key["condeferred"] == Value::Bool(true))
                .count(),
            1
        );
    }
    assert_ne!(before.0, after.0);
    assert_ne!(before.1, after.1);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_parent_modes_select_their_partition_constraints(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE orders (region int, id int, code text,
                    CONSTRAINT order_key PRIMARY KEY(region,id) DEFERRABLE,
                    CONSTRAINT order_code UNIQUE(region,code) INITIALLY DEFERRED
                 ) PARTITION BY LIST(region);
                 CREATE TABLE orders_east PARTITION OF orders FOR VALUES IN (1);
                 CREATE TABLE orders_west PARTITION OF orders FOR VALUES IN (2);
                 INSERT INTO orders VALUES (1,1,'a'),(1,2,'b'),(2,1,'a'),(2,2,'b')",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE orders SET id=3-id WHERE region=1;
                 DELETE FROM orders WHERE region=2 AND id=2;
                 CREATE TABLE orders_south PARTITION OF orders FOR VALUES IN (3);
                 INSERT INTO orders VALUES (3,1,'a')",
                &[],
            )
            .unwrap();
        },
        |db| {
            let rows = db
                .sql("SELECT region,id,code FROM orders ORDER BY region,id", &[])
                .unwrap()
                .rows;
            for (staging, check) in [
                (
                    "SET CONSTRAINTS order_key DEFERRED; INSERT INTO orders VALUES (1,1,'c')",
                    "SET CONSTRAINTS order_key IMMEDIATE",
                ),
                (
                    "INSERT INTO orders VALUES (2,3,'a')",
                    "SET CONSTRAINTS order_code IMMEDIATE",
                ),
            ] {
                db.sql("BEGIN", &[]).unwrap();
                db.sql(staging, &[]).unwrap();
                let error = db.sql(check, &[]).unwrap_err();
                assert_eq!(error.sqlstate(), Some("23505"));
                db.sql("ROLLBACK", &[]).unwrap();
            }
            rows
        },
    );
    assert_eq!(initial.len(), 4);
    assert_eq!(changed.len(), 4);
    assert_eq!(initial[0]["code"], Value::Str("a".into()));
    assert_eq!(changed[0]["code"], Value::Str("b".into()));
    assert_eq!(initial[2], changed[2]);
    assert_eq!(initial[3]["region"], Value::Int(2));
    assert_eq!(changed[3]["region"], Value::Int(3));
}
