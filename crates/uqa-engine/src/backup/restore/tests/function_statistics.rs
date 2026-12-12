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
fn restored_statistics_bindings_observe_only_the_new_database(#[case] provider: Provider) {
    let source = std::cell::OnceCell::new();
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source
                .set(std::sync::Arc::downgrade(&db.statistics))
                .unwrap();
            db.sql("CREATE ROLE observer; CREATE ROLE previous; CREATE ROLE incoming;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_single_function_counters(oid) TO observer,previous;
                CREATE SCHEMA tracked;
                CREATE FUNCTION tracked.kept(i int) RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN i+1; END$$;
                CREATE FUNCTION tracked.modified(i int) RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN i*2; END$$;
                CREATE FUNCTION tracked.removed() RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN 4; END$$;
                CREATE VIEW tracked.activity AS
                    SELECT funcname,calls FROM pg_catalog.pg_stat_user_functions WHERE schemaname='tracked';
                CREATE VIEW tracked.pending AS
                    SELECT funcname,calls FROM pg_catalog.pg_stat_xact_user_functions WHERE schemaname='tracked';
                CREATE VIEW tracked.observed AS
                    SELECT pg_catalog.pg_stat_get_function_calls('tracked.modified(int)'::regprocedure) AS calls;
                SET track_functions='pl'; SELECT tracked.kept(1), tracked.modified(1), tracked.removed();
                SELECT pg_stat_force_next_flush()", &[]).unwrap();
        },
        |db| {
            db.sql("REVOKE EXECUTE ON FUNCTION pg_stat_reset_single_function_counters(oid) FROM previous;
                GRANT EXECUTE ON FUNCTION pg_stat_reset_single_function_counters(oid) TO incoming;
                CREATE OR REPLACE FUNCTION tracked.modified(i int) RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN i*3; END$$;
                DROP FUNCTION tracked.removed();
                CREATE FUNCTION tracked.added() RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN 5; END$$;
                SELECT tracked.added(); SELECT pg_stat_force_next_flush()", &[]).unwrap();
        },
        |db| {
            let rows=db.sql("SELECT proname FROM pg_proc WHERE pronamespace='tracked'::regnamespace ORDER BY 1",&[]).unwrap().rows;
            let names = rows
                .into_iter()
                .map(|r| r["proname"].clone())
                .collect::<Vec<_>>();
            let access=["observer","previous","incoming"].map(|name| db.sql(&format!("SELECT has_function_privilege('{name}','pg_stat_reset_single_function_counters(oid)','EXECUTE') AS allowed"),&[]).unwrap().rows[0]["allowed"].clone());
            // The running source has prior calls. A restored database starts with independent counters.
            let baseline = db
                .sql("SELECT calls FROM tracked.observed", &[])
                .unwrap()
                .rows[0]["calls"]
                .clone();
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&std::sync::Arc::downgrade(&db.statistics));
            assert_eq!(baseline != Value::Null, original);
            if !original {
                assert!(db
                    .sql("SELECT * FROM tracked.activity", &[])
                    .unwrap()
                    .rows
                    .is_empty());
            }
            db.sql("SET track_functions='pl'; BEGIN", &[]).unwrap();
            let value = db
                .sql("SELECT tracked.kept(7)+tracked.modified(3) AS result", &[])
                .unwrap()
                .rows[0]["result"]
                .clone();
            let live = db
                .sql("SELECT funcname,calls FROM tracked.pending ORDER BY 1", &[])
                .unwrap()
                .rows;
            assert_eq!(live.len(), 2);
            assert!(live.iter().all(|row| row["calls"] == Value::Int(1)));
            db.sql("SELECT pg_stat_force_next_flush(); COMMIT", &[])
                .unwrap();
            assert!(db
                .sql("SELECT * FROM tracked.pending", &[])
                .unwrap()
                .rows
                .is_empty());
            let count = db
                .sql(
                    "SELECT calls FROM tracked.activity WHERE funcname='modified'",
                    &[],
                )
                .unwrap()
                .rows[0]["calls"]
                .clone();
            let previous = match baseline {
                Value::Null => 0,
                Value::Int(count) => count,
                _ => panic!("unexpected call count"),
            };
            assert_eq!(count, Value::Int(previous + 1));
            let added = names.contains(&Value::Str("added".into())).then(|| {
                db.sql("SELECT tracked.added() AS result", &[])
                    .unwrap()
                    .rows[0]["result"]
                    .clone()
            });
            (names, access, value, added)
        },
    );
    assert_eq!(
        initial.0,
        ["kept", "modified", "removed"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(
        changed.0,
        ["added", "kept", "modified"].map(|s| Value::Str(s.into()))
    );
    assert_eq!(initial.1, [true, true, false].map(Value::Bool));
    assert_eq!(changed.1, [true, false, true].map(Value::Bool));
    assert_eq!(initial.2, Value::Int(14));
    assert_eq!(changed.2, Value::Int(17));
    assert_eq!(initial.3, None);
    assert_eq!(changed.3, Some(Value::Int(5)));
}
