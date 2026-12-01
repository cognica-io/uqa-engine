//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::Value;
use uqa_engine::Engine;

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
}
