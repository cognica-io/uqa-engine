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
