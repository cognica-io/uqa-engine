//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn closing_a_second_writer_cannot_republish_a_retired_table(#[case] provider: usize) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let observer = crate::open_test_provider(provider, &dir.path().join("reports"));
    let writer = observer.new_session().unwrap();
    observer
        .sql(
            "CREATE TABLE old_table (id integer);
        CREATE TABLE retired_oids (relid oid);
        INSERT INTO retired_oids SELECT 'old_table'::regclass",
            &[],
        )
        .unwrap();
    writer
        .sql(
            "SELECT pg_stat_force_next_flush();INSERT INTO old_table VALUES (1)",
            &[],
        )
        .unwrap();
    observer
        .sql(
            "DROP TABLE old_table; CREATE TABLE old_table (id integer)",
            &[],
        )
        .unwrap();
    writer.close().unwrap();
    let row=&observer.sql("SELECT pg_stat_get_tuples_inserted(relid) AS retired, pg_stat_get_tuples_inserted('old_table'::regclass) AS fresh FROM retired_oids",&[]).unwrap().rows[0];
    assert_eq!(row["retired"], Value::Int(0));
    assert_eq!(row["fresh"], Value::Int(0));
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn table_and_index_views_share_the_session_statistics_snapshot(#[case] provider: usize) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let reader = crate::open_test_provider(provider, &dir.path().join("snapshots"));
    let writer = reader.new_session().unwrap();
    writer
        .sql(
            "CREATE SCHEMA copies;
         CREATE TABLE public.visible_scan (id integer PRIMARY KEY, v integer);
         CREATE TABLE copies.visible_scan (id integer PRIMARY KEY, v integer);
         INSERT INTO public.visible_scan VALUES (1,10);
         INSERT INTO copies.visible_scan VALUES (1,20);
         SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    let table = || {
        reader.sql(
        "SELECT idx_scan AS n FROM pg_stat_user_tables WHERE relid='public.visible_scan'::regclass",
        &[],
    ).unwrap().rows[0]["n"].clone()
    };
    let index = || {
        reader.sql(
        "SELECT idx_scan AS n FROM pg_stat_all_indexes WHERE indexrelid='public.visible_scan_pkey'::regclass",
        &[],
    ).unwrap().rows[0]["n"].clone()
    };
    let probe =
        || {
            writer.sql(
        "SELECT v FROM public.visible_scan WHERE id=1; SELECT pg_stat_force_next_flush()",
        &[],
    ).unwrap()
        };
    reader
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    assert_eq!(table(), Value::Int(0));
    probe();
    assert_eq!(index(), Value::Int(0));
    reader.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    assert_eq!(index(), Value::Int(1));
    assert_eq!(table(), Value::Int(1));
    writer
        .sql(
            "SELECT pg_stat_reset_single_table_counters('public.visible_scan_pkey'::regclass)",
            &[],
        )
        .unwrap();
    assert_eq!(table(), Value::Int(1));
    reader
        .sql("SET LOCAL stats_fetch_consistency='none'", &[])
        .unwrap();
    assert_eq!(index(), Value::Int(0));
    probe();
    assert_eq!(index(), Value::Int(1));
    assert_eq!(table(), Value::Int(1));
    reader
        .sql("COMMIT; SET search_path TO copies,public", &[])
        .unwrap();
    let shadow = reader.sql(
        "SELECT idx_scan,idx_tup_read FROM pg_stat_user_indexes WHERE indexrelid='visible_scan_pkey'::regclass",
        &[],
    ).unwrap();
    assert_eq!(shadow.rows[0]["idx_scan"], Value::Int(0));
    assert_eq!(shadow.rows[0]["idx_tup_read"], Value::Int(0));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn maintenance_totals_agree_with_each_catalog_function(#[case] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("times"));
    db.sql(
        "CREATE TABLE maintained(id int); INSERT INTO maintained VALUES(1)",
        &[],
    )
    .unwrap();
    for round in 0..=2 {
        if round > 0 {
            db.sql("VACUUM ANALYZE maintained", &[]).unwrap();
            db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
        }
        let rows=db.sql("SELECT total_analyze_time,total_autoanalyze_time,total_vacuum_time,total_autovacuum_time,
            pg_stat_get_total_analyze_time(relid) AS analyzed,pg_stat_get_total_autoanalyze_time(relid) AS autoanalyzed,
            pg_stat_get_total_vacuum_time(relid) AS vacuumed,pg_stat_get_total_autovacuum_time(relid) AS autovacuumed
            FROM pg_stat_user_tables WHERE relid='maintained'::regclass",&[]).unwrap().rows;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        for (column, reported) in [
            ("total_analyze_time", "analyzed"),
            ("total_autoanalyze_time", "autoanalyzed"),
            ("total_vacuum_time", "vacuumed"),
            ("total_autovacuum_time", "autovacuumed"),
        ] {
            assert_eq!(row[column], row[reported], "{column}");
            assert!(matches!(row[column],Value::Float(value) if value>=0.0 && value.fract()==0.0));
        }
        if round > 0 {
            assert_ne!(row["analyzed"], Value::Float(0.0));
            assert_ne!(row["vacuumed"], Value::Float(0.0));
        }
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn sequence_io_uses_the_database_and_session_statistics_boundaries(#[case] provider: usize) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let reader = crate::open_test_provider(provider, &dir.path().join("sequence-io"));
    let writer = reader.new_session().unwrap();
    writer
        .sql(
            "CREATE SEQUENCE io_sequence; SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    let reads = || {
        let rows = reader
            .sql(
                "SELECT blks_hit, pg_stat_get_blocks_fetched(relid) AS requests
                               FROM pg_statio_user_sequences WHERE relname='io_sequence'",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["blks_hit"], rows[0]["requests"]);
        rows[0]["blks_hit"].clone()
    };
    reader
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    assert_eq!(reads(), Value::Int(0));
    writer
        .sql(
            "BEGIN; SELECT nextval('io_sequence'); SELECT pg_stat_force_next_flush(); ROLLBACK",
            &[],
        )
        .unwrap();
    assert_eq!(reads(), Value::Int(0));
    reader.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    assert_eq!(reads(), Value::Int(1));
    writer
        .sql(
            "SELECT pg_stat_reset_single_table_counters('io_sequence'::regclass)",
            &[],
        )
        .unwrap();
    assert_eq!(reads(), Value::Int(1));
    reader.sql("COMMIT", &[]).unwrap();
    assert_eq!(reads(), Value::Int(0));
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn database_reports_follow_the_activity_and_cumulative_snapshots(#[case] provider: usize) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let reader = crate::open_test_provider(provider, &dir.path().join("database-statistics"));
    reader.sql("CREATE TABLE events(id int); SELECT pg_stat_force_next_flush(); SELECT pg_stat_reset()", &[]).unwrap();
    reader
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    let read = || {
        let mut result=reader.sql("SELECT numbackends,tup_inserted,sessions FROM pg_stat_database WHERE datname=current_database()",&[]).unwrap().rows;
        assert_eq!(result.len(), 1);
        result.remove(0)
    };
    // The first cumulative read applies the new fetch mode and clears prior activity.
    read();
    let first = read();
    assert_eq!(first["numbackends"], Value::Int(1));
    assert_eq!(first["tup_inserted"], Value::Int(0));
    let writer = reader.new_session().unwrap();
    writer
        .sql(
            "INSERT INTO events VALUES (1),(2); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    let held = read();
    assert_eq!(held["numbackends"], Value::Int(1));
    assert_eq!(held["tup_inserted"], Value::Int(0));
    assert_eq!(held["sessions"], Value::Int(0));
    reader.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    let fresh = read();
    assert_eq!(fresh["tup_inserted"], Value::Int(2));
    assert_eq!(fresh["sessions"], Value::Int(1));
    writer.sql("SELECT pg_stat_reset()", &[]).unwrap();
    drop(writer);
    let retained = read();
    assert_eq!(retained["numbackends"], Value::Int(2));
    assert_eq!(retained["tup_inserted"], Value::Int(2));
    reader.sql("COMMIT", &[]).unwrap();
    let after = read();
    assert_eq!(after["numbackends"], Value::Int(1));
    assert_eq!(after["tup_inserted"], Value::Int(0));
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn backend_and_shared_io_have_distinct_lifetimes_and_resets(#[case] provider: usize) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let reader = crate::open_test_provider(provider, &dir.path().join("backend-io"));
    let writer = reader.new_session().unwrap();
    let pid = writer.sql("SELECT pg_backend_pid() AS id", &[]).unwrap();
    let Value::Int(pid) = pid.rows[0]["id"] else {
        panic!("writer PID")
    };
    let sql=format!("SELECT hits FROM pg_stat_get_backend_io({pid}) WHERE object='relation' AND context='normal'");
    let local = || {
        reader
            .sql(&sql, &[])
            .unwrap()
            .rows
            .first()
            .map(|r| r["hits"].clone())
    };
    let shared = || {
        reader.sql("SELECT hits FROM pg_stat_io WHERE backend_type='client backend' AND object='relation' AND context='normal'",&[]).unwrap().rows[0]["hits"].clone()
    };
    writer
        .sql(
            "CREATE SEQUENCE statistics_source; SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    reader
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    assert_eq!(local(), Some(Value::Int(0)));
    writer
        .sql(
            "SELECT nextval('statistics_source'); SELECT pg_stat_force_next_flush()",
            &[],
        )
        .unwrap();
    assert_eq!(shared(), Value::Int(0));
    assert_eq!(local(), Some(Value::Int(0)));
    reader.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    assert_eq!(shared(), Value::Int(1));
    assert_eq!(local(), Some(Value::Int(1)));
    reader
        .sql("COMMIT; SELECT pg_stat_reset_shared('io')", &[])
        .unwrap();
    assert_eq!(shared(), Value::Int(0));
    assert_eq!(local(), Some(Value::Int(1)));
    reader
        .sql(&format!("SELECT pg_stat_reset_backend_stats({pid})"), &[])
        .unwrap();
    assert_eq!(local(), Some(Value::Int(0)));
    writer
        .sql("SELECT nextval('statistics_source')", &[])
        .unwrap();
    reader
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    assert_eq!(local(), Some(Value::Int(0)));
    drop(writer);
    assert_eq!(local(), None);
    assert_eq!(shared(), Value::Int(0));
    reader.sql("COMMIT", &[]).unwrap();
    assert_eq!(shared(), Value::Int(1));
}
