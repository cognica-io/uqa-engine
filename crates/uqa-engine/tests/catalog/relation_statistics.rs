//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

const DML: &str =
    include_str!("../../../../tests/parity/pg18/relation_statistics_dml.expected.json");
const TRUNCATE: &str =
    include_str!("../../../../tests/parity/pg18/relation_statistics_truncate.expected.json");
const TRACK: &str =
    include_str!("../../../../tests/parity/pg18/relation_statistics_track.expected.json");
const CONSTRAINTS: &str =
    include_str!("../../../../tests/parity/pg18/relation_statistics_constraints.expected.json");

const HOT: &str =
    include_str!("../../../../tests/parity/pg18/relation_statistics_hot.expected.json");
const LIFETIME: &str =
    include_str!("../../../../tests/parity/pg18/relation_statistics_lifetime.expected.json");

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn relation_statistics_match_postgresql(
    #[case] provider: usize,
    #[values(DML, TRUNCATE, TRACK, CONSTRAINTS, LIFETIME, HOT)] transcript: &str,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &dir.path().join("activity"));
    crate::pg18_oracle::verify(&engine, transcript);
}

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
