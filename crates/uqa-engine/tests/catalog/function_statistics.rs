//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const TRANSACTIONS: &str =
    include_str!("../../../../tests/parity/pg18/function_statistics_transactions.expected.json");
const NESTED: &str =
    include_str!("../../../../tests/parity/pg18/function_statistics_nested.expected.json");
const LIFECYCLE: &str =
    include_str!("../../../../tests/parity/pg18/function_statistics_lifecycle.expected.json");
const VIEWS: &str =
    include_str!("../../../../tests/parity/pg18/function_statistics_views.expected.json");
const SNAPSHOTS: &str =
    include_str!("../../../../tests/parity/pg18/function_statistics_snapshots.expected.json");
const METADATA: &str =
    include_str!("../../../../tests/parity/pg18/function_statistics_catalog.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn function_statistics_match_postgresql(
    #[case] provider: usize,
    #[values(VIEWS, SNAPSHOTS, METADATA, LIFECYCLE, NESTED, TRANSACTIONS)] transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &dir.path().join("activity"));
    crate::pg18_oracle::verify(&engine, transcript);
}

use uqa_core::Value;

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn reports_and_resets_respect_the_observers_statistics_snapshot(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let observer = crate::open_test_provider(provider, &dir.path().join("reports"));
    let writer = observer.new_session().unwrap();
    writer
        .sql(
            "CREATE FUNCTION counter_a() RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN 1; END$$;
        CREATE FUNCTION counter_b() RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN 2; END$$;
        SET track_functions='pl'; SELECT counter_a(); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    let read = |query: &str| observer.sql(query, &[]).unwrap().rows[0]["n"].clone();
    let count_a = "SELECT pg_stat_get_function_calls('counter_a()'::regprocedure) AS n";
    let count_b = "SELECT pg_stat_get_function_calls('counter_b()'::regprocedure) AS n";
    let pending = "SELECT pg_stat_get_xact_function_calls('counter_b()'::regprocedure) AS n";
    let timestamp = "SELECT pg_stat_get_snapshot_timestamp() AS n";
    observer
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    assert_eq!(read(timestamp), Value::Null);
    assert_eq!(read(count_a), Value::Int(1));
    let captured = read(timestamp);
    assert_ne!(captured, Value::Null);
    writer
        .sql(
            "BEGIN; SELECT counter_a(),counter_b(); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    assert_eq!(read(pending), Value::Null);
    assert_eq!(
        writer.sql(pending, &[]).unwrap().rows[0]["n"],
        Value::Int(1)
    );
    writer.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(writer.sql(pending, &[]).unwrap().rows[0]["n"], Value::Null);
    assert_eq!(read(count_b), Value::Null);
    assert_eq!(read(count_a), Value::Int(1));
    assert_eq!(read(timestamp), captured);
    observer
        .sql("SELECT pg_stat_clear_snapshot()", &[])
        .unwrap();
    assert_eq!(read(timestamp), Value::Null);
    assert_eq!(read(count_a), Value::Int(2));
    assert_eq!(read(count_b), Value::Int(1));
    observer
        .sql("SET LOCAL stats_fetch_consistency='cache'", &[])
        .unwrap();
    assert_eq!(read(timestamp), Value::Null);
    assert_eq!(read(count_a), Value::Int(2));
    writer
        .sql(
            "SELECT pg_stat_reset_single_function_counters('counter_a()'::regprocedure);
        SELECT counter_b(); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    assert_eq!(read(count_a), Value::Int(2));
    assert_eq!(read(count_b), Value::Int(2));
    observer
        .sql("SET LOCAL stats_fetch_consistency='none'", &[])
        .unwrap();
    assert_eq!(read(count_a), Value::Int(0));
    writer
        .sql("SELECT counter_a(); SELECT pg_stat_force_next_flush()", &[])
        .unwrap();
    assert_eq!(read(count_a), Value::Int(1));
    observer.sql("COMMIT", &[]).unwrap();
    writer.sql("SELECT counter_b()", &[]).unwrap();
    writer.close().unwrap();
    assert_eq!(read(count_b), Value::Int(3));
}

#[test]
fn independent_memory_engines_do_not_share_pending_or_published_calls() {
    let owner = uqa_engine::Engine::new();
    let peer = uqa_engine::Engine::new();
    for db in [&owner, &peer] {
        db.sql("CREATE FUNCTION counter_a() RETURNS int LANGUAGE plpgsql AS $$BEGIN RETURN 1; END$$; SET track_functions='pl'", &[]).unwrap();
    }
    let count = "SELECT pg_stat_get_function_calls('counter_a()'::regprocedure) AS calls";
    owner
        .sql(
            "BEGIN; SELECT counter_a(); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    assert_eq!(
        owner
            .sql("SELECT calls FROM pg_stat_xact_user_functions", &[])
            .unwrap()
            .rows[0]["calls"],
        Value::Int(1)
    );
    assert!(peer
        .sql("SELECT * FROM pg_stat_xact_user_functions", &[])
        .unwrap()
        .rows
        .is_empty());
    owner.sql("COMMIT", &[]).unwrap();
    assert_eq!(
        owner.sql(count, &[]).unwrap().rows[0]["calls"],
        Value::Int(1)
    );
    assert_eq!(peer.sql(count, &[]).unwrap().rows[0]["calls"], Value::Null);
}
