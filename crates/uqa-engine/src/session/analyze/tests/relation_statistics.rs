//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;

const DATABASE_METADATA: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_metadata.expected.json");
const DATABASE_TRANSACTIONS: &str = include_str!(
    "../../../../../../tests/parity/pg18/database_statistics_transactions.expected.json"
);
const DATABASE_DELTAS: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_deltas.expected.json");
const DATABASE_POINT: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_point.expected.json");
const DATABASE_EMPTY: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_empty.expected.json");
const DATABASE_FETCH: &str =
    include_str!("../../../../../../tests/parity/pg18/database_statistics_fetch.expected.json");
const SERVER_METADATA: &str =
    include_str!("../../../../../../tests/parity/pg18/server_statistics_metadata.expected.json");
const SERVER_IO: &str =
    include_str!("../../../../../../tests/parity/pg18/server_statistics_io.expected.json");
const SERVER_ACTIONS: &str =
    include_str!("../../../../../../tests/parity/pg18/server_statistics_actions.expected.json");
const SERVER_SNAPSHOTS: &str =
    include_str!("../../../../../../tests/parity/pg18/server_statistics_snapshots.expected.json");
const SERVER_RESETS: &str =
    include_str!("../../../../../../tests/parity/pg18/server_statistics_resets.expected.json");
const SERVER_SLRU: &str =
    include_str!("../../../../../../tests/parity/pg18/server_statistics_slru.expected.json");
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
        IO_LIFETIME,
        DATABASE_METADATA,
        DATABASE_TRANSACTIONS,
        DATABASE_DELTAS,
        DATABASE_POINT,
        DATABASE_EMPTY,
        DATABASE_FETCH,
        SERVER_METADATA,
        SERVER_IO,
        SERVER_ACTIONS,
        SERVER_SNAPSHOTS,
        SERVER_RESETS,
        SERVER_SLRU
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
        "SELECT ag_catalog.create_graph('vertices'); SELECT ag_catalog.create_vlabel('vertices','Account')",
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

#[test]
fn database_counts_the_last_temporary_file_handle_in_its_creating_session() {
    use std::io::Write;
    use uqa_core::Value;
    let engine = crate::Engine::new();
    let other = crate::Engine::new();
    let usage = |db: &crate::Engine| {
        db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
        let rows=db.sql("SELECT temp_files,temp_bytes FROM pg_stat_database WHERE datname=current_database()",&[]).unwrap().rows;
        (rows[0]["temp_files"].clone(), rows[0]["temp_bytes"].clone())
    };
    assert_eq!(usage(&engine), (Value::Int(0), Value::Int(0)));
    let (last, bytes) = {
        let _scope = engine.runtime.diagnostics.io_context().enter();
        let mut file = uqa_storage::temporary_file::TemporaryFile::new().unwrap();
        file.write_all(b"temporary tuple").unwrap();
        let bytes = std::fs::metadata(file.path()).unwrap().len();
        (file.reopen().unwrap(), i64::try_from(bytes).unwrap())
    };
    assert!(bytes > 0);
    assert_eq!(usage(&engine), (Value::Int(0), Value::Int(0)));
    {
        let _scope = other.runtime.diagnostics.io_context().enter();
        drop(last);
    }
    assert_eq!(usage(&other), (Value::Int(0), Value::Int(0)));
    assert_eq!(usage(&engine), (Value::Int(1), Value::Int(bytes)));
    engine.sql("SELECT pg_stat_reset()", &[]).unwrap();
    assert_eq!(usage(&engine), (Value::Int(0), Value::Int(0)));
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn database_reports_follow_the_activity_and_cumulative_snapshots(#[case] provider: Provider) {
    use uqa_core::Value;

    let dir = tempfile::tempdir().unwrap();
    let reader = provider.open(&dir.path().join("database-statistics"));
    reader.drive_statistics_manually();
    reader
        .sql(
            "CREATE TABLE events(id int);
             SELECT pg_stat_force_next_flush();
             SELECT pg_stat_reset()",
            &[],
        )
        .unwrap();
    reader
        .sql("BEGIN; SET LOCAL stats_fetch_consistency='snapshot'", &[])
        .unwrap();
    let read = || {
        let mut rows = reader
            .sql(
                "SELECT numbackends, tup_inserted, sessions
                 FROM pg_stat_database WHERE datname = current_database()",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    };
    // The first cumulative read applies the new fetch mode and clears prior activity.
    read();
    let first = read();
    assert_eq!(first["numbackends"], Value::Int(1));
    assert_eq!(first["tup_inserted"], Value::Int(0));
    let writer = reader.new_session().unwrap();
    writer.drive_statistics_manually();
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
    assert_eq!(fresh["numbackends"], Value::Int(2));
    assert_eq!(fresh["tup_inserted"], Value::Int(2));
    assert_eq!(fresh["sessions"], Value::Int(1));

    // The maintenance backend belongs to the database but does not log in as a client.
    let worker = reader.open_test_maintenance_session();
    assert_eq!(read()["numbackends"], Value::Int(2));
    reader.sql("SELECT pg_stat_clear_snapshot()", &[]).unwrap();
    let active = read();
    assert_eq!(active["numbackends"], Value::Int(3));
    assert_eq!(active["sessions"], Value::Int(1));
    writer.sql("SELECT pg_stat_reset()", &[]).unwrap();
    drop(writer);
    let retained = read();
    assert_eq!(retained["numbackends"], Value::Int(3));
    assert_eq!(retained["tup_inserted"], Value::Int(2));
    reader.sql("COMMIT", &[]).unwrap();
    let after = read();
    assert_eq!(after["numbackends"], Value::Int(2));
    assert_eq!(after["tup_inserted"], Value::Int(0));
    assert_eq!(after["sessions"], Value::Int(0));
    drop(worker);
    assert_eq!(read()["numbackends"], Value::Int(1));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn database_records_document_writes_once(#[case] provider: Provider) {
    use std::collections::BTreeMap;
    use uqa_core::Value;

    let dir = tempfile::tempdir().unwrap();
    let engine = provider.open(&dir.path().join("document-activity"));
    engine.drive_statistics_manually();
    engine
        .sql("CREATE TABLE activity (id int PRIMARY KEY, v int)", &[])
        .unwrap();
    let row = |id| BTreeMap::from([("id".into(), Value::Int(id)), ("v".into(), Value::Int(1))]);
    engine.add_document("activity", 1, row(1)).unwrap();
    engine
        .patch_document_fields(
            "activity",
            1,
            &BTreeMap::from([("v".into(), Value::Int(2))]),
            &BTreeMap::new(),
        )
        .unwrap();
    engine
        .sql(
            "CREATE INDEX activity_expression ON activity ((v + 1)) WHERE id > 0",
            &[],
        )
        .unwrap();
    engine.add_document("activity", 1, row(1)).unwrap();
    engine.add_document("activity", 1, row(1)).unwrap();
    engine.add_document("activity", 1, row(2)).unwrap();
    engine.delete_document("activity", 1).unwrap();
    engine.delete_document("activity", 1).unwrap();
    engine
        .sql("SELECT pg_stat_force_next_flush()", &[])
        .unwrap();
    let records = engine.sql("SELECT n_tup_ins,n_tup_upd,n_tup_hot_upd,n_tup_del FROM pg_stat_user_tables WHERE relname='activity'", &[]).unwrap().rows;
    assert_eq!(records.len(), 1);
    let counters = &records[0];
    assert_eq!(counters["n_tup_ins"], Value::Int(1));
    assert_eq!(counters["n_tup_upd"], Value::Int(4));
    assert_eq!(counters["n_tup_hot_upd"], Value::Int(2));
    assert_eq!(counters["n_tup_del"], Value::Int(1));
}

#[test]
fn server_wal_reports_follow_the_bound_session_without_an_explain_observer() {
    use uqa_core::{
        io_usage::{IOContext, IOEvent, WALUsage},
        Value,
    };
    let db = crate::Engine::new();
    let context = db.runtime.diagnostics.io_context();
    assert!(!context.timing_enabled());
    db.sql("SET track_io_timing=on", &[]).unwrap();
    assert!(context.timing_enabled());
    let update = WALUsage {
        records: 5,
        full_page_images: 2,
        bytes: 9001,
        buffers_full: 1,
    };
    {
        let _scope = context.enter();
        IOContext::record(IOEvent::WAL(update));
    }
    db.sql("SELECT pg_stat_force_next_flush()", &[]).unwrap();
    let group = |source: &str| {
        db.sql(&format!("SELECT wal_records,wal_fpi,wal_bytes::bigint AS bytes,wal_buffers_full FROM {source}"),&[]).unwrap().rows
    };
    let own = || group("pg_stat_get_backend_wal(pg_backend_pid())");
    let report = group("pg_stat_wal");
    assert_eq!(own(), report);
    for (name, value) in [
        ("wal_records", update.records),
        ("wal_fpi", update.full_page_images),
        ("bytes", update.bytes),
        ("wal_buffers_full", update.buffers_full),
    ] {
        assert_eq!(report[0][name], Value::Int(value.cast_signed()));
    }
    db.sql(
        "SELECT pg_stat_reset_shared('wal');RESET track_io_timing",
        &[],
    )
    .unwrap();
    assert!(!context.timing_enabled());
    assert_eq!(own(), report);
    assert_eq!(group("pg_stat_wal")[0]["wal_records"], Value::Int(0));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prepared_transaction_statistics_match_postgresql(#[case] provider: Provider) {
    const STATISTICS: &str = include_str!(
        "../../../../../../tests/parity/pg18/prepared_transactions_statistics.expected.json"
    );
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open_with_startup(
        &directory.path().join("prepared"),
        crate::tests::prepared_transactions::configured(),
    );
    // The reference publishes pending tuple counts without any intervening ANALYZE.
    engine.drive_statistics_manually();
    crate::tests::pg18_oracle::verify(&engine, STATISTICS);
}
