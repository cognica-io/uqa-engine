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

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn role_setting_row_locks_coordinate_sessions_and_savepoints(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let holder = crate::open_test_provider(provider, &directory.path().join("source"));
    let probe = holder.new_session().unwrap();
    execute(&holder, "CREATE ROLE catalog_lock_member");
    execute(&holder, "ALTER ROLE ALL SET work_mem = '5MB'");
    execute(
        &holder,
        "ALTER ROLE ALL IN DATABASE uqa SET work_mem = '6MB'",
    );
    execute(&holder, "BEGIN");
    execute(&holder, "SAVEPOINT before_setting_lock");
    let q = "SELECT 1 FROM pg_catalog.pg_db_role_setting AS s WHERE s.setdatabase = 0";
    let result = holder.sql(&format!("{q} FOR UPDATE OF s"), &[]).unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(probe.sql(q, &[]).unwrap().rows.len(), 1);
    assert_eq!(
        probe
            .sql(&format!("{q} FOR KEY SHARE NOWAIT"), &[])
            .unwrap_err()
            .sqlstate(),
        Some("55P03")
    );
    assert!(probe
        .sql(&format!("{q} FOR UPDATE SKIP LOCKED"), &[])
        .unwrap()
        .rows
        .is_empty());
    assert_eq!(
        probe
            .sql(
                "SELECT 1 FROM pg_db_role_setting WHERE setdatabase <> 0 FOR UPDATE NOWAIT",
                &[]
            )
            .unwrap()
            .rows
            .len(),
        1
    );
    execute(&holder, "ROLLBACK TO before_setting_lock");
    assert_eq!(
        probe
            .sql(&format!("{q} FOR UPDATE NOWAIT"), &[])
            .unwrap()
            .rows
            .len(),
        1
    );
    execute(&holder, "ROLLBACK");
    execute(&holder, "BEGIN");
    let joined = holder
        .sql(
            "SELECT 1 FROM pg_authid a JOIN pg_db_role_setting s ON s.setdatabase = 0
         WHERE a.rolname = 'catalog_lock_member' FOR SHARE OF a,s",
            &[],
        )
        .unwrap();
    assert_eq!(joined.rows.len(), 1);
    for query in [
        "SELECT 1 FROM pg_authid WHERE rolname = 'catalog_lock_member' FOR UPDATE NOWAIT",
        "SELECT 1 FROM pg_db_role_setting WHERE setdatabase = 0 FOR UPDATE NOWAIT",
    ] {
        assert_eq!(probe.sql(query, &[]).unwrap_err().sqlstate(), Some("55P03"));
    }
    execute(&holder, "ROLLBACK");
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn role_setting_locks_follow_catalog_writes(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("source"));
    let reader = db.new_session().unwrap();
    execute(&db, "ALTER ROLE ALL SET work_mem = '5MB'");
    execute(&db, "BEGIN");
    execute(&db, "ALTER ROLE ALL SET work_mem = '9MB'");
    let q = "SELECT setconfig[1] AS value FROM pg_db_role_setting WHERE setdatabase = 0";
    assert_eq!(
        reader.sql(q, &[]).unwrap().rows[0]["value"],
        Value::Str("work_mem=5MB".into())
    );
    assert_eq!(
        reader
            .sql(&format!("{q} FOR KEY SHARE NOWAIT"), &[])
            .unwrap()
            .rows
            .len(),
        1
    );
    assert_eq!(
        reader
            .sql(&format!("{q} FOR SHARE NOWAIT"), &[])
            .unwrap_err()
            .sqlstate(),
        Some("55P03")
    );
    assert_eq!(
        reader
            .sql(&format!("{q} FOR UPDATE NOWAIT"), &[])
            .unwrap_err()
            .sqlstate(),
        Some("55P03")
    );
    execute(&db, "COMMIT");
    assert_eq!(
        reader
            .sql(&format!("{q} FOR UPDATE NOWAIT"), &[])
            .unwrap()
            .rows[0]["value"],
        Value::Str("work_mem=9MB".into())
    );
    execute(&db, "BEGIN; ALTER ROLE ALL RESET work_mem");
    assert_eq!(
        reader
            .sql(&format!("{q} FOR KEY SHARE NOWAIT"), &[])
            .unwrap_err()
            .sqlstate(),
        Some("55P03")
    );
    execute(&db, "ROLLBACK");
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn role_setting_lock_rechecks_the_selected_generation(#[case] provider: usize) {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    };
    use uqa_engine::{SQLFunctionOptions, SQLFunctionVolatility};
    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("source"));
    execute(&writer, "ALTER ROLE ALL SET work_mem = '5MB'");
    for (fixed, keep_row, delete) in [
        (false, true, false),
        (false, false, false),
        (true, true, false),
        (false, true, true),
    ] {
        execute(&writer, "ALTER ROLE ALL SET work_mem = '5MB'");
        let (ready_tx, ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release = Mutex::new(release_rx);
        let first = AtomicBool::new(true);
        let gate_name = format!("setting_scan_{fixed}_{keep_row}_{delete}");
        writer
            .register_scalar_function_with_options(
                &gate_name,
                SQLFunctionOptions::read_only(SQLFunctionVolatility::Volatile),
                move |_args: &[Value]| {
                    if first.swap(false, Ordering::SeqCst) {
                        ready_tx.send(()).unwrap();
                        release
                            .lock()
                            .unwrap()
                            .recv_timeout(crate::waits::COMPLETION)
                            .unwrap();
                    }
                    Ok(Value::Int(1))
                },
            )
            .unwrap();
        let reader = writer.new_session().unwrap();
        if fixed {
            execute(&reader, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        }
        let predicate = if keep_row {
            "s.setdatabase = 0"
        } else {
            "s.setconfig[1] = 'work_mem=5MB'"
        };
        let query = format!("SELECT s.setconfig[1] AS setting, {gate_name}() AS gate FROM pg_db_role_setting s WHERE {predicate} ORDER BY gate FOR UPDATE OF s");
        let worker = std::thread::spawn(move || reader.sql(&query, &[]));
        ready_rx.recv_timeout(crate::waits::COMPLETION).unwrap();
        execute(
            &writer,
            if delete {
                "ALTER ROLE ALL RESET work_mem"
            } else {
                "ALTER ROLE ALL SET work_mem = '9MB'"
            },
        );
        release_tx.send(()).unwrap();
        let result = worker.join().unwrap();
        if fixed {
            assert_eq!(result.unwrap_err().sqlstate(), Some("40001"));
        } else if keep_row && !delete {
            let rows = result.unwrap().rows;
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["setting"], Value::Str("work_mem=9MB".into()));
        } else {
            assert!(result.unwrap().rows.is_empty());
        }
    }
}
