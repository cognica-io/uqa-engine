//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;

const IO_LIFETIME: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_lifetime.expected.json"
);
const IO_METADATA: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_metadata.expected.json"
);
const IO_ACCESS: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_io_access.expected.json");
const IO_SEQUENCE: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_sequence.expected.json"
);
const IO_INTROSPECTION: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_io_introspection.expected.json"
);
const MUTATION_SCAN: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_mutation_scan.expected.json"
);
const INDEX_LIFETIME: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_index_lifetime.expected.json"
);
const INDEX: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_index.expected.json");
const VIEW_METADATA: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_view_metadata.expected.json"
);
const VIEW_ACCESS: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_view_access.expected.json"
);
const ACCESS: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_access.expected.json");
const DML: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_dml.expected.json");
const TRUNCATE: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_truncate.expected.json");
const TRACK: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_track.expected.json");
const CONSTRAINTS: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_constraints.expected.json"
);

const MAINTENANCE: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_maintenance.expected.json"
);
const MAINTENANCE_TRANSACTION: &str = include_str!(
    "../../../../../../tests/parity/pg18/relation_statistics_maintenance_tx.expected.json"
);
const PROCEDURE: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_procedure.expected.json");
const HOT: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_hot.expected.json");
const LIFETIME: &str =
    include_str!("../../../../../../tests/parity/pg18/relation_statistics_lifetime.expected.json");

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn relation_statistics_match_postgresql(
    #[case] provider: Provider,
    #[values(
        DML,
        TRUNCATE,
        TRACK,
        CONSTRAINTS,
        LIFETIME,
        HOT,
        MAINTENANCE,
        MAINTENANCE_TRANSACTION,
        PROCEDURE,
        ACCESS,
        INDEX,
        MUTATION_SCAN,
        INDEX_LIFETIME,
        VIEW_METADATA,
        VIEW_ACCESS,
        IO_METADATA,
        IO_ACCESS,
        IO_SEQUENCE,
        IO_INTROSPECTION,
        IO_LIFETIME
    )]
    transcript: &str,
) {
    super::verify_statistics(provider, transcript);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_shared_accelerator_uses_declared_key_positions(#[case] provider: Provider) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("positions"));
    db.drive_statistics_manually();
    db.sql(
        "CREATE TABLE keyed(a integer,b integer,v text);
            CREATE INDEX key_ba ON keyed(b,a);
            CREATE UNIQUE INDEX key_ab ON keyed(a,b);
            INSERT INTO keyed VALUES (1,1,'first'),(1,2,'second'),(2,3,'other');
            SELECT pg_stat_force_next_flush()",
        &[],
    )
    .unwrap();
    for (scans, query) in [
        (1, "SELECT v FROM keyed WHERE a=1"),
        (2, "SELECT v FROM public.keyed WHERE a=1"),
    ] {
        let records = db.sql(query, &[]).unwrap();
        assert_eq!(records.rows.len(), 2);
        db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
        let indexes = db
            .sql(
                "SELECT indexrelname,idx_scan,idx_tup_read FROM pg_stat_user_indexes
             WHERE relname='keyed' ORDER BY indexrelname",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(indexes.len(), 2);
        for (row, (name, expected)) in indexes.iter().zip([("key_ab", scans), ("key_ba", 0)]) {
            assert_eq!(row["indexrelname"], Value::Str(name.into()));
            assert_eq!(
                row["idx_scan"],
                Value::Int(expected),
                "{query}: {indexes:?}"
            );
            assert_eq!(row["idx_tup_read"], Value::Int(2 * expected));
        }
    }
    db.sql(
        "CREATE SCHEMA other;
         CREATE TABLE other.keyed(a integer,b integer,v text);
         CREATE INDEX key_ab ON other.keyed(a,b);
         INSERT INTO other.keyed VALUES (1,1,'other');
         SET search_path = other,public",
        &[],
    )
    .unwrap();
    let query = db.sql("SELECT v FROM keyed WHERE a=1", &[]).unwrap();
    assert_eq!(query.rows[0]["v"], Value::Str("other".into()));
    db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
    let rows=db.sql(
        "SELECT schemaname,idx_scan FROM pg_stat_user_indexes WHERE indexrelname='key_ab' ORDER BY 1",
        &[],
    ).unwrap().rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["schemaname"], Value::Str("other".into()));
    assert_eq!(rows[0]["idx_scan"], Value::Int(1));
    assert_eq!(rows[1]["idx_scan"], Value::Int(2));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_membership_scan_counts_each_distinct_index_search(#[case] provider: Provider) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("probes"));
    db.drive_statistics_manually();
    db.sql(
        "CREATE TABLE requested(k text);
            CREATE TABLE available(k text PRIMARY KEY,v text);
            INSERT INTO available SELECT 'k' || i, 'v' || i FROM generate_series(1,256) g(i);
            INSERT INTO requested VALUES ('k7'),('k9'),('k9'),('missing'),(NULL);
            SELECT pg_stat_force_next_flush()",
        &[],
    )
    .unwrap();
    let records = db
        .sql(
            "SELECT v FROM available WHERE k IN (SELECT k FROM requested)",
            &[],
        )
        .unwrap();
    assert_eq!(records.rows.len(), 2);
    db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
    let stats=db.sql("SELECT idx_scan,idx_tup_read,idx_tup_fetch FROM pg_stat_user_indexes WHERE relname='available'",&[]).unwrap().rows;
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0]["idx_scan"], Value::Int(3), "{stats:?}");
    assert_eq!(stats[0]["idx_tup_read"], Value::Int(2));
    assert_eq!(stats[0]["idx_tup_fetch"], Value::Int(2));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn graph_label_tables_share_the_class_inventory(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("labels"));
    db.drive_statistics_manually();
    db.sql(
        "SELECT create_graph('vertices'); SELECT create_vlabel('vertices','Account')",
        &[],
    )
    .unwrap();
    let labels=db.sql("SELECT c.oid AS relid,c.relname FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='vertices' AND c.relkind='r' ORDER BY c.relname",&[]).unwrap().rows;
    assert_eq!(labels.len(), 3, "{labels:?}");
    for view in [
        "pg_stat_all_tables",
        "pg_stat_user_tables",
        "pg_stat_xact_all_tables",
        "pg_stat_xact_user_tables",
    ] {
        let actual=db.sql(&format!("SELECT relid,relname FROM pg_catalog.{view} WHERE schemaname='vertices' AND seq_scan=0 ORDER BY relname"),&[]).unwrap().rows;
        assert_eq!(actual, labels, "{view}");
    }
    for view in ["pg_stat_sys_tables", "pg_stat_xact_sys_tables"] {
        assert!(db
            .sql(
                &format!("SELECT relid FROM pg_catalog.{view} WHERE schemaname='vertices'"),
                &[]
            )
            .unwrap()
            .rows
            .is_empty());
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn a_failed_scan_counts_visits_through_the_failing_row(#[case] provider: Provider) {
    use uqa_core::Value;
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("interrupted"));
    db.drive_statistics_manually();
    db.sql(
        "CREATE TABLE interrupted(v integer);
         INSERT INTO interrupted VALUES (1),(2),(3),(4);
         SELECT pg_stat_force_next_flush()",
        &[],
    )
    .unwrap();
    let error = db
        .sql("SELECT v FROM interrupted WHERE 12/(v-2)>0", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"));
    db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
    let rows = db
        .sql(
            "SELECT seq_scan,seq_tup_read FROM pg_stat_user_tables WHERE relname='interrupted'",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["seq_scan"], Value::Int(1));
    assert_eq!(rows[0]["seq_tup_read"], Value::Int(2));
}
