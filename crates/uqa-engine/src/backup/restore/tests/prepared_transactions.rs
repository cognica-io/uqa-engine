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
                "CREATE TABLE pending_changes(id integer PRIMARY KEY,v text) WITH (autovacuum_enabled = false); \
                INSERT INTO pending_changes VALUES (1,'first'),(2,'second'),(3,'third'); ANALYZE pending_changes",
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
            let state = || {
                db.measured_relation_size("public.pending_changes")
                    .unwrap()
                    .unwrap()
            };
            let observed = observations(db);
            assert!(!state().dirty());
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
                assert_eq!(serde_json::to_value(state()).unwrap()["changes"], 1);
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
fn prepared_grants_descriptions_and_sequence_restart_follow_the_outcome(
    #[case] provider: Provider,
) {
    use uqa_core::Value;
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql(
                "CREATE ROLE bookkeeper; CREATE TABLE ledger(id integer); \
                    CREATE SEQUENCE shipments START 5; SELECT nextval('shipments')",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql(
                "BEGIN; GRANT SELECT ON ledger TO bookkeeper; \
                    COMMENT ON TABLE ledger IS 'transactions'; \
                    ALTER SEQUENCE shipments RESTART WITH 28; \
                    CREATE VIEW totals AS SELECT 1 AS n; COMMENT ON VIEW totals IS 'batch'; \
                    PREPARE TRANSACTION 'audit'",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN; CREATE SEQUENCE discarded; PREPARE TRANSACTION 'discard'",
                &[],
            )
            .unwrap();
        },
        |db, side| {
            let pending = db
                .sql("SELECT gid FROM pg_prepared_xacts ORDER BY gid", &[])
                .unwrap()
                .rows;
            if side == Observation::Restored {
                let changed = !pending.is_empty();
                if changed {
                    db.sql("ROLLBACK PREPARED 'discard'", &[]).unwrap();
                    db.sql("COMMIT PREPARED 'audit'", &[]).unwrap();
                    let description = db
                        .sql(
                            "SELECT obj_description('totals'::regclass,'pg_class') AS note",
                            &[],
                        )
                        .unwrap();
                    assert_eq!(description.rows[0]["note"], Value::Str("batch".into()));
                }
                let result = db
                    .sql(
                        "SELECT obj_description('ledger'::regclass,'pg_class') AS note, \
                    has_table_privilege('bookkeeper','ledger','SELECT') AS visible, \
                    nextval('shipments') AS n, to_regclass('discarded') IS NULL AS rolled_back",
                        &[],
                    )
                    .unwrap();
                let row = &result.rows[0];
                assert_eq!(row["n"], Value::Int(if changed { 28 } else { 6 }));
                assert_eq!(row["visible"], Value::Bool(changed));
                assert_eq!(
                    row["note"],
                    if changed {
                        Value::Str("transactions".into())
                    } else {
                        Value::Null
                    }
                );
                assert_eq!(row["rolled_back"], Value::Bool(true));
            }
            pending
        },
    );
    assert!(before.is_empty());
    assert_eq!(after.len(), 2);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prepared_definitions_merge_only_their_own_changes_after_restore(#[case] provider: Provider) {
    use uqa_core::Value;
    let ((before, _), (after, _)) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql(
                "CREATE TABLE deliveries(id integer PRIMARY KEY); \
                 INSERT INTO deliveries VALUES (1); \
                 CREATE SEQUENCE existing START 16; \
                 CREATE VIEW obsolete AS SELECT 0 AS id; \
                 CREATE VIEW invoices AS SELECT id FROM deliveries",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN; CREATE VIEW incoming AS SELECT * FROM deliveries; \
                 CREATE SEQUENCE event_ids START 76; \
                 CREATE OR REPLACE VIEW invoices AS SELECT id+1 AS id FROM deliveries; \
                 DROP VIEW obsolete; PREPARE TRANSACTION 'definitions'",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql(
                "CREATE VIEW independent AS SELECT 31 AS id; \
                    CREATE SEQUENCE unrelated START 24",
                &[],
            )
            .unwrap();
            assert_eq!(
                db.sql("SELECT nextval('existing') AS n", &[]).unwrap().rows[0]["n"],
                Value::Int(16)
            );
        },
        |db, side| {
            let pending = db
                .sql(
                    "SELECT gid, transaction, to_regclass('independent') IS NOT NULL AS modified \
                     FROM pg_prepared_xacts",
                    &[],
                )
                .unwrap()
                .rows;
            assert_eq!(pending.len(), 1);
            let modified = pending[0]["modified"] == Value::Bool(true);
            let stored = crate::tests::providers::stored_sequence_position(db, "existing");
            let state = db.sequence_state("existing").unwrap().unwrap().1;
            assert_eq!(state.called, modified);
            if side == Observation::Live {
                assert_eq!(state.current, 16);
                if db.is_persistent() {
                    assert_eq!(stored.0, state.current + state.log_count * state.increment);
                }
            } else {
                assert_eq!((state.current, state.called, state.log_count), stored);
                db.sql("COMMIT PREPARED 'definitions'", &[]).unwrap();
                assert_eq!(db.sequence_state("existing").unwrap().unwrap().1, state);
                let expected = if state.called {
                    state.current + state.increment
                } else {
                    state.current
                };
                let result = db
                    .sql(
                        "SELECT nextval('event_ids') AS n, nextval('existing') AS e, \
                     to_regclass('obsolete') IS NULL AS removed, \
                     (SELECT id FROM incoming) AS original, (SELECT id FROM invoices) AS revised",
                        &[],
                    )
                    .unwrap();
                let row = &result.rows[0];
                assert_eq!(row["n"], Value::Int(76));
                assert_eq!(row["original"], Value::Int(1));
                assert_eq!(row["revised"], Value::Int(2));
                assert_eq!(row["removed"], Value::Bool(true));
                assert_eq!(row["e"], Value::Int(expected));
                if modified {
                    let extra = db
                        .sql("SELECT id, nextval('unrelated') AS n FROM independent", &[])
                        .unwrap();
                    assert_eq!(extra.rows[0]["id"], Value::Int(31));
                    assert_eq!(extra.rows[0]["n"], Value::Int(24));
                }
            }
            (pending, stored)
        },
    );
    assert_eq!(before[0]["modified"], Value::Bool(false));
    assert_eq!(after[0]["modified"], Value::Bool(true));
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

#[test]
fn restored_prepared_analysis_retains_changes_sampled_after_detach() {
    use uqa_core::Value;

    let (initial, changed) = compare_live_and_restored(
        Provider::Memory,
        |path| {
            let db = Provider::Memory.open_with_startup(path, configured());
            db.sql(
                "CREATE TABLE readings(v integer) WITH (autovacuum_enabled=false);
                 INSERT INTO readings VALUES (1), (2);
                 ANALYZE readings;
                 INSERT INTO readings VALUES (3)",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN;
                 ANALYZE readings;
                 PREPARE TRANSACTION 'sample'",
                &[],
            )
            .unwrap();
            assert_eq!(db.column_stats("readings").unwrap()["v"].row_count, 3);
            (db, ())
        },
        |db| {
            db.sql("INSERT INTO readings VALUES (4), (5)", &[]).unwrap();
            assert_eq!(db.column_stats("readings").unwrap()["v"].row_count, 5);
        },
        |db, side| {
            let rows = db.try_query_column_stats("public.readings").unwrap()["v"].row_count;
            if side == Observation::Restored {
                db.sql("COMMIT PREPARED 'sample'", &[]).unwrap();
                let state = db
                    .measured_relation_size("public.readings")
                    .unwrap()
                    .unwrap();
                assert_eq!(serde_json::to_value(state).unwrap()["changes"], rows - 3);
                let sample = db.try_query_column_stats("public.readings").unwrap();
                assert_eq!(sample["v"].max_value, Some(Value::Int(3)));
                assert_eq!(db.column_stats("readings").unwrap()["v"].row_count, rows);
            }
            rows
        },
    );
    assert_eq!((initial, changed), (3, 5));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prepared_table_options_preserve_statistics_across_restores(#[case] provider: Provider) {
    use uqa_core::Value;

    let (initial, changed) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql(
                "CREATE TABLE readings(v integer) WITH (autovacuum_enabled=false);
                 INSERT INTO readings VALUES (1), (2);
                 ANALYZE readings;
                 INSERT INTO readings VALUES (3)",
                &[],
            )
            .unwrap();
            db.sql(
                "BEGIN;
                 ALTER TABLE readings SET (autovacuum_analyze_threshold=7);
                 PREPARE TRANSACTION 'policy'",
                &[],
            )
            .unwrap();
            (db, ())
        },
        |db| {
            db.sql("COMMIT PREPARED 'policy'", &[]).unwrap();
            db.sql(
                "BEGIN;
                 ALTER TABLE readings RENAME TO history;
                 PREPARE TRANSACTION 'rename'",
                &[],
            )
            .unwrap();
        },
        |db, side| {
            let pending = db
                .sql("SELECT gid FROM pg_prepared_xacts", &[])
                .unwrap()
                .rows;
            assert_eq!(pending.len(), 1);
            if side == Observation::Restored {
                let name = if pending[0]["gid"] == Value::Str("policy".into()) {
                    db.sql("COMMIT PREPARED 'policy'", &[]).unwrap();
                    "public.readings"
                } else {
                    db.sql("COMMIT PREPARED 'rename'", &[]).unwrap();
                    "public.history"
                };
                let state = db.measured_relation_size(name).unwrap().unwrap();
                assert_eq!(serde_json::to_value(state).unwrap()["changes"], 1);
                let stats = db.try_query_column_stats(name).unwrap();
                assert_eq!(stats["v"].max_value, Some(Value::Int(2)));
                let options = db.sql(&format!("SELECT reloptions::text AS opts FROM pg_class WHERE oid = '{name}'::regclass"), &[]).unwrap();
                assert_eq!(
                    options.rows[0]["opts"],
                    Value::Str("{autovacuum_enabled=false,autovacuum_analyze_threshold=7}".into())
                );
                let rows = db
                    .sql(&format!("SELECT v FROM {name} ORDER BY v"), &[])
                    .unwrap()
                    .rows;
                assert_eq!(
                    rows.into_iter()
                        .map(|row| row["v"].clone())
                        .collect::<Vec<_>>(),
                    [1, 2, 3].map(Value::Int)
                );
            }
            pending[0]["gid"].clone()
        },
    );
    assert_eq!(initial, Value::Str("policy".into()));
    assert_eq!(changed, Value::Str("rename".into()));
}
