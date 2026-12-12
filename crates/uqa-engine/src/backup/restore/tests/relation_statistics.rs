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
fn stored_table_counter_bindings_use_the_restored_database(#[case] provider: Provider) {
    let source = std::cell::OnceCell::new();
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source
                .set(std::sync::Arc::downgrade(&db.statistics))
                .unwrap();
            db.sql(
                "CREATE ROLE previous; CREATE ROLE incoming;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_single_table_counters(oid) TO previous;
                CREATE SCHEMA tracked;
                CREATE TABLE tracked.events (id int, v int);
                INSERT INTO tracked.events VALUES (1,10),(2,20),(3,30);
                CREATE VIEW tracked.activity AS SELECT
                    pg_stat_get_tuples_inserted('tracked.events'::regclass) AS published,
                    pg_stat_get_xact_tuples_inserted('tracked.events'::regclass) AS pending;
                SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "REVOKE EXECUTE ON FUNCTION pg_stat_reset_single_table_counters(oid) FROM previous;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_single_table_counters(oid) TO incoming;
                DELETE FROM tracked.events WHERE id=1;
                UPDATE tracked.events SET v=25 WHERE id=2;
                INSERT INTO tracked.events VALUES (4,40);
                SELECT pg_stat_force_next_flush()",
                &[],
            )
            .unwrap();
        },
        |db| {
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&std::sync::Arc::downgrade(&db.statistics));
            let rows = db
                .sql("SELECT id,v FROM tracked.events ORDER BY id", &[])
                .unwrap()
                .rows;
            let values: Vec<_> = rows.into_iter().map(|row| row["v"].clone()).collect();
            let access = ["previous","incoming"].map(|role|db.sql(&format!("SELECT has_function_privilege('{role}','pg_stat_reset_single_table_counters(oid)','EXECUTE') AS allowed"), &[]).unwrap().rows[0]["allowed"].clone());

            let read = || {
                db.sql("SELECT * FROM tracked.activity", &[])
                    .unwrap()
                    .rows
                    .remove(0)
            };
            let initial = read();
            assert_eq!(initial["pending"], Value::Int(0));
            assert_eq!(initial["published"] != Value::Int(0), original);
            db.sql(
                "SELECT pg_stat_reset_single_table_counters('tracked.events'::regclass);
                BEGIN; INSERT INTO tracked.events VALUES (5,50)",
                &[],
            )
            .unwrap();
            let active = read();
            assert_eq!(active["published"], Value::Int(0));
            assert_eq!(active["pending"], Value::Int(1));
            db.sql("ROLLBACK; SELECT pg_stat_force_next_flush()", &[])
                .unwrap();
            let after = read();
            assert_eq!(after["published"], Value::Int(1));
            assert_eq!(after["pending"], Value::Int(0));
            (values, access)
        },
    );
    assert_eq!(initial.0, [10, 20, 30].map(Value::Int));
    assert_eq!(changed.0, [25, 30, 40].map(Value::Int));
    assert_eq!(initial.1, [true, false].map(Value::Bool));
    assert_eq!(changed.1, [false, true].map(Value::Bool));
}
