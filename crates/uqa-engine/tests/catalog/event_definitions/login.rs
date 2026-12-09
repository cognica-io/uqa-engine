//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_core::Value;
use uqa_engine::Engine;

fn flag(observer: &Engine) -> Value {
    observer
        .sql(
            "SELECT dathasloginevt FROM pg_database WHERE datname = current_database()",
            &[],
        )
        .unwrap()
        .rows[0]["dathasloginevt"]
        .clone()
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn authenticated_login_uses_enabled_handlers_and_retires_database_flag(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let observer = crate::open_test_provider(provider, &directory.path().join("login"));
    let execute = |sql| {
        observer.sql(sql, &[]).unwrap();
    };
    execute(
        "CREATE ROLE observing_client LOGIN SUPERUSER;
             CREATE TABLE login_log(n bigint GENERATED ALWAYS AS IDENTITY, note text);
             CREATE FUNCTION record_login() RETURNS event_trigger LANGUAGE plpgsql AS $$
               BEGIN INSERT INTO login_log(note) VALUES (TG_EVENT||'/'||TG_TAG); END $$",
    );
    let create = "CREATE EVENT TRIGGER record_login ON login EXECUTE FUNCTION record_login()";
    let logged_in = || {
        observer.new_session_for_user("observing_client").unwrap();
    };
    let rows = || {
        let notes: Vec<_> = observer
            .sql("SELECT note FROM login_log ORDER BY n", &[])
            .unwrap()
            .rows
            .into_iter()
            .map(|mut row| row.remove("note").unwrap())
            .collect();
        execute("DELETE FROM login_log");
        notes
    };
    let fired = [Value::Str("login/LOGIN".into())];
    assert_eq!(flag(&observer), Value::Bool(false));
    execute("BEGIN");
    execute(create);
    assert_eq!(flag(&observer), Value::Bool(true));
    execute("ROLLBACK");
    assert_eq!(flag(&observer), Value::Bool(false));
    execute(create);
    assert!(rows().is_empty());
    execute("ALTER ROLE observing_client SET session_replication_role = replica");
    logged_in();
    assert!(rows().is_empty());
    assert_eq!(flag(&observer), Value::Bool(true));
    execute("ALTER ROLE observing_client RESET session_replication_role");
    logged_in();
    assert_eq!(rows(), fired);
    execute("ALTER EVENT TRIGGER record_login DISABLE");
    assert_eq!(flag(&observer), Value::Bool(true));
    execute("ALTER ROLE observing_client SET event_triggers = off");
    logged_in();
    assert_eq!(flag(&observer), Value::Bool(true));
    execute("ALTER ROLE observing_client RESET event_triggers");
    logged_in();
    assert_eq!(flag(&observer), Value::Bool(false));
    execute("ALTER EVENT TRIGGER record_login ENABLE REPLICA");
    assert_eq!(flag(&observer), Value::Bool(true));
    logged_in();
    assert_eq!(flag(&observer), Value::Bool(true));
    assert!(rows().is_empty());
    execute("ALTER ROLE observing_client SET session_replication_role = replica");
    logged_in();
    assert_eq!(rows(), fired);
    execute("BEGIN; DROP EVENT TRIGGER record_login; ROLLBACK");
    logged_in();
    assert_eq!(rows(), fired);
    execute("DROP EVENT TRIGGER record_login");
    assert_eq!(flag(&observer), Value::Bool(true));
    logged_in();
    assert_eq!(flag(&observer), Value::Bool(false));
    assert!(rows().is_empty());

    execute("ALTER ROLE observing_client RESET session_replication_role");
    execute(create);
    execute("CREATE FUNCTION refuse_login() RETURNS event_trigger LANGUAGE plpgsql AS $$
               BEGIN INSERT INTO login_log(note) VALUES ('rejected'); RAISE EXCEPTION 'intentional login error'; END $$;
             CREATE EVENT TRIGGER z_refuse ON login EXECUTE FUNCTION refuse_login()");
    let error = observer
        .new_session_for_user("observing_client")
        .err()
        .expect("login must fail");
    assert_eq!(error.sqlstate(), Some("P0001"));
    assert!(rows().is_empty());
    execute("ALTER ROLE observing_client SET event_triggers = off");
    logged_in();
    assert!(rows().is_empty());
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn login_flag_cleanup_updates_its_existing_database_tuple(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("login_snapshots"));
    let reader = writer.new_session().unwrap();
    let execute = |db: &Engine, sql| {
        db.sql(sql, &[]).unwrap();
    };
    let sample = |label, expected: (bool, bool)| {
        assert_eq!(
            (flag(&writer), flag(&reader)),
            (Value::Bool(expected.0), Value::Bool(expected.1)),
            "{label}"
        );
    };
    let repeatable = "BEGIN ISOLATION LEVEL REPEATABLE READ";
    execute(
        &writer,
        "CREATE FUNCTION observe() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN NULL; END $$",
    );
    execute(&reader, repeatable);
    sample("original snapshot", (false, false));
    execute(
        &writer,
        "CREATE EVENT TRIGGER observe ON login EXECUTE FUNCTION observe()",
    );
    sample("new tuple after create", (true, false));
    execute(&reader, "COMMIT");
    execute(&reader, repeatable);
    sample("snapshot with flag", (true, true));
    execute(&writer, "ALTER EVENT TRIGGER observe DISABLE");
    sample("disabled before login", (true, true));
    drop(writer.new_session().unwrap());
    sample("in-place clear", (false, false));
    execute(&writer, "ALTER EVENT TRIGGER observe ENABLE");
    sample("new tuple after enable", (true, false));
    execute(&reader, "COMMIT");
    execute(&reader, repeatable);
    sample("snapshot after enable", (true, true));
    execute(&writer, "DROP EVENT TRIGGER observe");
    drop(writer.new_session().unwrap());
    sample("in-place clear after drop", (false, false));
    execute(&reader, "ROLLBACK");
}
