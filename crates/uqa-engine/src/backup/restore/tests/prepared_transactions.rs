//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_live_and_restored, Observation};
use crate::{
    tests::{prepared_transactions::configured, providers::Provider},
    Engine,
};

fn observations(db: &Engine) -> [Vec<uqa_sql::ResultRow>; 3] {
    [
        "SELECT transaction,gid,prepared,owner,database FROM pg_prepared_xacts ORDER BY gid",
        "SELECT locktype,mode,relation::regclass::text,transactionid \
         FROM pg_locks WHERE pid IS NULL ORDER BY 1,2,3,transactionid::text",
        "SELECT id,v,xmin,ctid FROM pending_changes ORDER BY id",
    ]
    .map(|sql| db.sql(sql, &[]).unwrap().rows)
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn pending_writes_and_locks_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql(
                "CREATE TABLE pending_changes(id integer PRIMARY KEY,v text); \
                INSERT INTO pending_changes VALUES (1,'first'),(2,'second'),(3,'third')",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN; \
                UPDATE pending_changes SET v='changed' WHERE id=1; \
                PREPARE TRANSACTION 'keep'",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN; DELETE FROM pending_changes WHERE id=2; PREPARE TRANSACTION 'retire'",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql("ROLLBACK PREPARED 'retire'", &[]).unwrap();
            db.sql(
                "BEGIN; DELETE FROM pending_changes WHERE id=3; PREPARE TRANSACTION 'added'",
                &[],
            )
            .unwrap();
        },
        |db, side| {
            let observed = observations(db);
            assert_eq!(observed[0].len(), 2);
            assert!(observed[1].len() >= 2);
            assert_eq!(observed[2].len(), 3);
            if side == Observation::Restored {
                db.sql("COMMIT PREPARED 'keep'", &[]).unwrap();
                let remaining = db
                    .sql(
                        "SELECT format('ROLLBACK PREPARED %L',gid) AS command \
                    FROM pg_prepared_xacts",
                        &[],
                    )
                    .unwrap()
                    .rows;
                assert_eq!(remaining.len(), 1);
                let uqa_core::Value::Str(command) = &remaining[0]["command"] else {
                    panic!("expected a rollback statement")
                };
                db.sql(command, &[]).unwrap();
                let finished = observations(db);
                assert!(finished[0].is_empty());
                assert!(finished[1].is_empty());
                assert_eq!(finished[2].len(), 3);
                assert_eq!(
                    db.sql("SELECT id FROM pending_changes WHERE v='changed'", &[])
                        .unwrap()
                        .rows
                        .len(),
                    1
                );
                assert_eq!(finished[2][1..], observed[2][1..]);
            }
            observed
        },
    );
    assert_eq!(before[2], after[2]);
    assert_ne!(before[0], after[0]);
    assert!(before[0].iter().any(|row| after[0].contains(row)));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn changes_to_unpublished_tables_survive_restore(#[case] provider: Provider) {
    use uqa_core::Value;
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql(
                "BEGIN; \
                CREATE TABLE held_declaration(id integer PRIMARY KEY, v integer CHECK (v > 0)); \
                CREATE INDEX held_lookup ON held_declaration(v); \
                INSERT INTO held_declaration VALUES (1,10); \
                PREPARE TRANSACTION 'held_creation'",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql("COMMIT PREPARED 'held_creation'", &[]).unwrap();
            db.sql(
                "BEGIN; \
                INSERT INTO held_declaration VALUES (2,20); \
                DROP TABLE held_declaration; \
                PREPARE TRANSACTION 'held_removal'",
                &[],
            )
            .unwrap();
        },
        |db, side| {
            let state = db
                .sql(
                    "SELECT gid, to_regclass('held_declaration') IS NULL AS hidden \
                FROM pg_prepared_xacts",
                    &[],
                )
                .unwrap()
                .rows;
            assert_eq!(state.len(), 1);
            if side == Observation::Restored {
                if state[0]["hidden"] == Value::Bool(true) {
                    db.sql("COMMIT PREPARED 'held_creation'", &[]).unwrap();
                    let rows = db
                        .sql(
                            "SELECT id,v,to_regclass('held_lookup') IS NOT NULL AS indexed \
                        FROM held_declaration WHERE v=10",
                            &[],
                        )
                        .unwrap()
                        .rows;
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0]["id"], Value::Int(1));
                    assert_eq!(rows[0]["v"], Value::Int(10));
                    assert_eq!(rows[0]["indexed"], Value::Bool(true));
                    assert!(db
                        .sql("INSERT INTO held_declaration VALUES (2,0)", &[])
                        .is_err());
                } else {
                    db.sql("COMMIT PREPARED 'held_removal'", &[]).unwrap();
                    assert_eq!(
                        db.sql(
                            "SELECT to_regclass('held_declaration') IS NULL AS gone",
                            &[]
                        )
                        .unwrap()
                        .rows[0]["gone"],
                        Value::Bool(true)
                    );
                }
            }
            state
        },
    );
    assert_eq!(before[0]["hidden"], Value::Bool(true));
    assert_eq!(after[0]["hidden"], Value::Bool(false));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_pending_rename_keeps_untouched_rows_and_indexes_after_restore(#[case] provider: Provider) {
    use uqa_core::Value;
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql(
                "CREATE TABLE original(k int PRIMARY KEY,v text); \
                CREATE INDEX lookup_v ON original(v); \
                INSERT INTO original VALUES (1,'retained')",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql(
                "BEGIN; ALTER TABLE original RENAME TO renamed; PREPARE TRANSACTION 'rename'",
                &[],
            )
            .unwrap();
        },
        |db, side| {
            let state = db
                .sql("SELECT gid,transaction FROM pg_prepared_xacts", &[])
                .unwrap()
                .rows;
            if side == Observation::Restored {
                let original_name = state.is_empty();
                if !original_name {
                    db.sql("COMMIT PREPARED 'rename'", &[]).unwrap();
                }
                let query = if original_name {
                    "SELECT k,v FROM original WHERE v='retained'"
                } else {
                    "SELECT k,v FROM renamed WHERE v='retained'"
                };
                let rows = db.sql(query, &[]).unwrap().rows;
                assert_eq!(rows.len(), 1, "{rows:?}");
                assert_eq!(rows[0]["k"], Value::Int(1));
                assert_eq!(rows[0]["v"], Value::Str("retained".into()));
                assert_eq!(
                    db.sql("SELECT to_regclass('lookup_v') IS NOT NULL AS indexed", &[])
                        .unwrap()
                        .rows[0]["indexed"],
                    Value::Bool(true)
                );
            }
            state
        },
    );
    assert!(before.is_empty());
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["gid"], Value::Str("rename".into()));
}
