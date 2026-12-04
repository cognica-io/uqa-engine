//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn large_object_pages_metadata_and_privileges_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/large_object_catalog_oracle.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn large_object_descriptors_retain_reads_and_follow_transaction_boundaries(
    #[case] provider: usize,
) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    let execute = |sql: &str| {
        engine
            .sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"))
    };
    let value = |expr: &str| execute(&format!("SELECT {expr} AS v")).rows[0]["v"].clone();
    let fails = |sql: &str, state: &str, message: &str| {
        let error = engine.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some(state), "{sql}: {error}");
        assert!(error.to_string().contains(message), "{sql}: {error}");
    };
    assert_eq!(
        value("lo_from_bytea(8101, decode('001122','hex'))"),
        Value::Int(8101)
    );
    execute("BEGIN");
    assert_eq!(value("lo_open(8101, 262144)"), Value::Int(0));
    assert_eq!(value("lo_open(8101, 131072)"), Value::Int(1));
    assert_eq!(value("lowrite(1, decode('ff','hex'))"), Value::Int(1));
    assert_eq!(value("loread(0, 5)"), Value::Bytes(vec![0, 17, 34]));
    assert_eq!(value("lo_lseek(1, 0, 0)"), Value::Int(0));
    assert_eq!(value("loread(1, 5)"), Value::Bytes(vec![255, 17, 34]));
    execute("SAVEPOINT fd");
    assert_eq!(value("lo_close(1)"), Value::Int(0));
    assert_eq!(value("lo_open(8101, 131072)"), Value::Int(1));
    assert_eq!(
        value("lo_lseek64(0, 2147483648, 0)"),
        Value::Int(2_147_483_648)
    );
    fails("SELECT lo_tell(0)", "22003", "lo_tell result out of range");
    execute("ROLLBACK TO fd");
    assert_eq!(value("lo_tell64(0)"), Value::Int(2_147_483_648));
    fails(
        "SELECT lo_tell(1)",
        "42704",
        "invalid large-object descriptor",
    );
    execute("ROLLBACK TO fd");
    execute("COMMIT");
    fails(
        "SELECT lo_tell64(0)",
        "42704",
        "invalid large-object descriptor",
    );
    assert_eq!(value("lo_get(8101)"), Value::Bytes(vec![255, 17, 34]));
    execute("BEGIN");
    assert_eq!(value("lo_open(8101,262144)"), Value::Int(0));
    execute("SAVEPOINT before_unlink");
    assert_eq!(value("lo_unlink(8101)"), Value::Int(1));
    execute("ROLLBACK TO before_unlink");
    fails(
        "SELECT loread(0,1)",
        "42704",
        "invalid large-object descriptor",
    );
    execute("ROLLBACK TO before_unlink");
    assert_eq!(value("lo_open(8101,262144)"), Value::Int(0));
    assert_eq!(value("loread(0,3)"), Value::Bytes(vec![255, 17, 34]));
    execute("COMMIT");
    fails(
        "SELECT loread(-1,2147483647)",
        "XX000",
        "invalid memory alloc request size",
    );
    execute("BEGIN READ ONLY");
    assert_eq!(value("lo_create(NULL::oid)"), Value::Null);
    assert_eq!(
        value("CASE WHEN false THEN lo_create(8102) END"),
        Value::Null
    );
    assert_eq!(value("lo_get(8101, 1, 5)"), Value::Bytes(vec![17, 34]));
    fails("SELECT lo_open(8101,131072)", "25006", "lo_open(INV_WRITE)");
    execute("ROLLBACK");
    assert_eq!(
        value("has_largeobject_privilege(8101,'UPDATE')"),
        Value::Bool(true)
    );
    assert_eq!(
        value("has_largeobject_privilege('public',8101,'SELECT')"),
        Value::Bool(false)
    );
    assert_eq!(
        value("has_largeobject_privilege(8102,'UPDATE')"),
        Value::Null
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn large_object_writes_observe_only_the_creating_sessions_committed_objects(
    #[case] provider: usize,
) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("source"));
    let reader = writer.new_session().unwrap();
    for end in ["ROLLBACK", "COMMIT"] {
        writer
            .sql("BEGIN; SELECT lo_from_bytea(8102,decode('61','hex'))", &[])
            .unwrap();
        for session in [&reader, &writer.new_session().unwrap()] {
            for sql in [
                "SELECT lo_put(8102,0,decode('62','hex'))",
                "SELECT lo_open(8102,131072)",
                "SELECT lo_get(8102)",
            ] {
                let error = session.sql(sql, &[]).unwrap_err();
                assert_eq!(error.sqlstate(), Some("42704"), "{sql}: {error}");
            }
            assert!(session
                .sql(
                    "SELECT oid FROM pg_largeobject_metadata WHERE oid=8102",
                    &[]
                )
                .unwrap()
                .rows
                .is_empty());
        }
        assert_eq!(
            writer.sql("SELECT lo_get(8102) AS v", &[]).unwrap().rows[0]["v"],
            Value::Bytes(vec![0x61])
        );
        writer.sql(end, &[]).unwrap();
        if end == "ROLLBACK" {
            assert_eq!(
                reader
                    .sql("SELECT lo_get(8102)", &[])
                    .unwrap_err()
                    .sqlstate(),
                Some("42704")
            );
        }
    }
    reader
        .sql("SELECT lo_put(8102,0,decode('62','hex'))", &[])
        .unwrap();
    assert_eq!(
        writer.sql("SELECT lo_get(8102) AS v", &[]).unwrap().rows[0]["v"],
        Value::Bytes(vec![0x62])
    );
}

#[test]
fn serialized_large_object_descriptor_and_cursor_keep_their_opening_pages() {
    use std::sync::Arc;
    use uqa_core::Value;
    use uqa_storage_sqlite::{Catalog, ManagedConnection, SQLiteStorageBackend};
    let directory = tempfile::tempdir().unwrap();
    let connection = ManagedConnection::open(&directory.path().join("serialized.db")).unwrap();
    let engine = uqa_engine::Engine::from_persistent_backends(
        Arc::new(Catalog::open(connection.clone()).unwrap()),
        Arc::new(SQLiteStorageBackend::new(connection)),
    )
    .unwrap();
    let exec = |sql| engine.sql(sql, &[]).unwrap();
    exec("SELECT lo_from_bytea(8103,decode('61','hex'))");
    exec("SELECT lo_from_bytea(-1,decode('aa','hex'))");
    exec("CREATE VIEW public.pg_class AS SELECT lo_get(8103) AS frozen");
    exec("SET search_path = public, pg_catalog");
    exec("BEGIN");
    exec("DECLARE holding CURSOR FOR SELECT data FROM pg_largeobject WHERE loid=8103");
    exec("DECLARE bytes CURSOR FOR SELECT pg_catalog.lo_get(8103) AS frozen");
    exec("DECLARE signed_oid CURSOR FOR SELECT lo_get(-1) AS frozen");
    exec("DECLARE shadowed CURSOR FOR SELECT frozen FROM pg_class");
    assert_eq!(
        exec("SELECT lo_open(8103,262144) AS v").rows[0]["v"],
        Value::Int(0)
    );
    exec("SELECT lo_put(8103,0,decode('62','hex'))");
    exec("SELECT lo_put(4294967295,0,decode('bb','hex'))");
    assert_eq!(
        exec("SELECT lo_get(8103) AS v").rows[0]["v"],
        Value::Bytes(vec![0x62])
    );
    assert_eq!(
        exec("SELECT loread(0,1) AS v").rows[0]["v"],
        Value::Bytes(vec![0x61])
    );
    assert_eq!(
        exec("FETCH ALL FROM holding").rows[0]["data"],
        Value::Bytes(vec![0x61])
    );
    assert_eq!(
        exec("FETCH ALL FROM bytes").rows[0]["frozen"],
        Value::Bytes(vec![0x61])
    );
    assert_eq!(
        exec("FETCH ALL FROM signed_oid").rows[0]["frozen"],
        Value::Bytes(vec![0xaa])
    );
    assert_eq!(
        exec("FETCH ALL FROM shadowed").rows[0]["frozen"],
        Value::Bytes(vec![0x61])
    );
    exec("COMMIT");
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn large_object_grants_and_pages_survive_reopen(#[case] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source");
    {
        let engine = crate::open_test_provider(provider, &path);
        engine
            .sql(
                "CREATE ROLE lo_reader; BEGIN;
                    SELECT lo_from_bytea(73001, decode('aabb','hex'));
                    SELECT lo_put(73001, 4, decode('ff','hex'));
                    GRANT SELECT ON LARGE OBJECT 73001 TO lo_reader;
                    COMMIT; BEGIN; SELECT lo_unlink(73001); ROLLBACK",
                &[],
            )
            .unwrap();
    }
    {
        let engine = crate::open_test_provider(provider, &path);
        engine.sql("SET ROLE lo_reader", &[]).unwrap();
        let read = engine
            .sql("SELECT encode(lo_get(73001,0,5), 'hex') AS bytes", &[])
            .unwrap();
        assert_eq!(read.rows[0]["bytes"], Value::Str("aabb0000ff".into()));
        let denied = engine
            .sql("SELECT lo_put(73001,0,decode('aa','hex'))", &[])
            .unwrap_err();
        assert_eq!(denied.sqlstate(), Some("42501"), "{denied}");
        engine
            .sql("RESET ROLE; SELECT lo_unlink(73001)", &[])
            .unwrap();
    }
    let engine = crate::open_test_provider(provider, &path);
    let missing = engine.sql("SELECT lo_get(73001)", &[]).unwrap_err();
    assert_eq!(missing.sqlstate(), Some("42704"), "{missing}");
    assert!(engine
        .sql("SELECT 1 FROM pg_largeobject WHERE loid=73001", &[])
        .unwrap()
        .rows
        .is_empty());
}
