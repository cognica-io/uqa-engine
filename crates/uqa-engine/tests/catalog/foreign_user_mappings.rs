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
fn foreign_user_mappings_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("mappings"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!(
            "../../../../tests/parity/pg18/foreign_user_mapping_catalog_oracle.expected.json"
        ),
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn mapping_changes_and_role_visibility_survive_reopen(#[case] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mappings");
    let query = "SELECT umid, usename, umoptions::text AS options FROM pg_user_mappings WHERE srvname = 'mapping_reopen' ORDER BY umid";
    let initial = {
        let db = crate::open_test_provider(provider, &path);
        db.sql(
            "CREATE ROLE reader; CREATE SERVER mapping_reopen FOREIGN DATA WRAPPER memory_fdw;
                GRANT USAGE ON FOREIGN SERVER mapping_reopen TO reader;
                CREATE USER MAPPING FOR reader SERVER mapping_reopen OPTIONS (route 'first');
                CREATE USER MAPPING FOR PUBLIC SERVER mapping_reopen OPTIONS (route 'public')",
            &[],
        )
        .unwrap();
        db.sql(query, &[]).unwrap().rows
    };
    let changed = {
        let db = crate::open_test_provider(provider, &path);
        assert_eq!(db.sql(query, &[]).unwrap().rows, initial);
        db.sql("SET ROLE reader", &[]).unwrap();
        let visible = db.sql(query, &[]).unwrap().rows;
        assert_eq!(visible[0]["options"], initial[0]["options"]);
        assert_eq!(visible[1]["options"], Value::Null);
        db.sql("RESET ROLE; ALTER USER MAPPING FOR reader SERVER mapping_reopen OPTIONS (SET route 'second'); DROP USER MAPPING FOR PUBLIC SERVER mapping_reopen", &[]).unwrap();
        db.sql(query, &[]).unwrap().rows
    };
    let db = crate::open_test_provider(provider, &path);
    assert_eq!(db.sql(query, &[]).unwrap().rows, changed);
    assert_eq!(changed.len(), 1);
    assert_eq!(initial[0]["umid"], changed[0]["umid"]);
    assert_eq!(changed[0]["options"], Value::Str("{route=second}".into()));
}
