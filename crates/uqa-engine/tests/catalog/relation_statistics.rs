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
