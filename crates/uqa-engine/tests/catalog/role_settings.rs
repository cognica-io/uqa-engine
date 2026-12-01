//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::Value;
use uqa_engine::Engine;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn role_catalog_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/role_settings_catalog_oracle.expected.json"),
    );
}

fn execute(engine: &Engine, query: &str) {
    engine
        .sql(query, &[])
        .unwrap_or_else(|error| panic!("{query}: {error}"));
}

fn check_work_mem(engine: &Engine, value: &str, reset: &str, source: &str) {
    let result = engine
        .sql(
            "SELECT setting, reset_val, source FROM pg_settings WHERE name = 'work_mem'",
            &[],
        )
        .unwrap();
    assert_eq!(result.rows.len(), 1);
    for (column, expected) in [("setting", value), ("reset_val", reset), ("source", source)] {
        assert_eq!(
            result.rows[0][column],
            Value::Str(expected.to_owned()),
            "{column}"
        );
    }
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn login_defaults_follow_database_and_role_precedence(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("source"));
    execute(&db, "CREATE ROLE setting_login LOGIN");
    let login = || db.new_session_for_user("setting_login").unwrap();
    let existing = login();
    execute(&db, "ALTER ROLE ALL SET work_mem TO '6MB'");
    check_work_mem(&login(), "6144", "6144", "global");
    execute(&db, "ALTER DATABASE uqa SET work_mem TO '7MB'");
    check_work_mem(&login(), "7168", "7168", "database");
    execute(&db, "ALTER ROLE setting_login SET work_mem TO '8MB'");
    check_work_mem(&login(), "8192", "8192", "user");
    execute(
        &db,
        "ALTER ROLE setting_login IN DATABASE uqa SET work_mem TO '9MB'",
    );
    let user = login();
    check_work_mem(&user, "9216", "9216", "database user");
    execute(&user, "SET work_mem TO '10MB'");
    check_work_mem(&user, "10240", "9216", "session");
    execute(&user, "RESET work_mem");
    check_work_mem(&user, "9216", "9216", "database user");
    user.set_client_parameter("work_mem", "11MB").unwrap();
    check_work_mem(&user, "11264", "11264", "client");
    check_work_mem(&existing, "65536", "65536", "default");
    let admin = db.new_session().unwrap();
    execute(&admin, "SET ROLE setting_login");
    check_work_mem(&admin, "7168", "7168", "database");
    execute(&db, "ALTER ROLE setting_login IN DATABASE uqa RESET ALL");
    check_work_mem(&login(), "8192", "8192", "user");
    check_work_mem(&user, "11264", "11264", "client");
    execute(&db, "CREATE ROLE global_login_role");
    execute(&db, "CREATE ROLE database_login_role");
    execute(
        &db,
        "GRANT global_login_role, database_login_role TO setting_login",
    );
    execute(&db, "ALTER ROLE ALL SET role TO 'global_login_role'");
    execute(
        &db,
        "ALTER ROLE setting_login IN DATABASE uqa SET role TO 'database_login_role'",
    );
    let user = login();
    assert_eq!(user.show_variable("role").unwrap(), "database_login_role");
    execute(&user, "SET ROLE NONE");
    assert_eq!(user.show_variable("role").unwrap(), "none");
    execute(&user, "RESET ROLE");
    assert_eq!(user.show_variable("role").unwrap(), "database_login_role");
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn login_defaults_and_credentials_survive_persistent_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("roles");
    let shadow = |db: &Engine| {
        db.sql(
            "SELECT passwd, valuntil::text AS expires, useconfig::text AS config
             FROM pg_catalog.pg_shadow WHERE usename = 'saved_login'",
            &[],
        )
        .unwrap()
        .rows
    };
    let saved = {
        let db = crate::open_test_provider(provider, &path);
        execute(&db, "CREATE ROLE saved_login LOGIN PASSWORD 'reopen fixture' VALID UNTIL '2035-06-07 12:00:00+00'");
        execute(&db, "ALTER ROLE saved_login SET work_mem TO '8MB'");
        execute(
            &db,
            "ALTER ROLE saved_login IN DATABASE uqa SET work_mem TO '9MB'",
        );
        let rows = shadow(&db);
        assert_eq!(rows.len(), 1);
        assert!(
            matches!(&rows[0]["passwd"], Value::Str(value) if value.starts_with("SCRAM-SHA-256$4096:"))
        );
        assert_eq!(
            rows[0]["expires"],
            Value::Str("2035-06-07 12:00:00+00".into())
        );
        assert_eq!(rows[0]["config"], Value::Str("{work_mem=8MB}".into()));
        rows
    };
    {
        let db = crate::open_test_provider(provider, &path);
        assert_eq!(shadow(&db), saved);
        check_work_mem(
            &db.new_session_for_user("saved_login").unwrap(),
            "9216",
            "9216",
            "database user",
        );
        execute(&db, "BEGIN; ALTER ROLE saved_login PASSWORD NULL; ALTER ROLE saved_login RESET ALL; ROLLBACK");
        assert_eq!(shadow(&db), saved);
        execute(&db, "DROP ROLE saved_login; CREATE ROLE saved_login LOGIN");
    }
    let db = crate::open_test_provider(provider, &path);
    let rows = shadow(&db);
    assert_eq!(rows.len(), 1);
    for column in ["passwd", "expires", "config"] {
        assert_eq!(rows[0][column], Value::Null, "{column}");
    }
    check_work_mem(
        &db.new_session_for_user("saved_login").unwrap(),
        "65536",
        "65536",
        "default",
    );
}
