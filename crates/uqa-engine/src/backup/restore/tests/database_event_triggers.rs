//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_source_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_event_trigger_names_filters_modes_and_firing(#[case] provider: Provider) {
    let observe = |db: &crate::Engine| {
        let catalog = db.sql(
                "SELECT t.oid,t.evtname::text AS name,t.evtevent::text,t.evtowner,t.evtfoid,t.evtenabled::text,t.evttags,p.proname::text,
                        t.evtowner=(SELECT oid FROM pg_roles WHERE rolname='saved_event_owner') AS transferred
                   FROM pg_event_trigger t JOIN pg_proc p ON t.evtfoid=p.oid ORDER BY t.evtname", &[],
            ).unwrap().rows;
        db.sql("BEGIN; CREATE TABLE event_probe (v integer)", &[])
            .unwrap();
        let fired = db
            .sql("SELECT event,tag FROM saved_events ORDER BY event,tag", &[])
            .unwrap()
            .rows;
        db.sql("ROLLBACK", &[]).unwrap();
        (catalog, fired)
    };
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE ROLE saved_event_owner SUPERUSER;
                 CREATE TABLE saved_events (event text, tag text);
                 CREATE FUNCTION watch_ddl() RETURNS event_trigger LANGUAGE plpgsql AS $$
                   BEGIN INSERT INTO saved_events VALUES (TG_EVENT,TG_TAG); END $$;
                 CREATE EVENT TRIGGER kept ON ddl_command_end WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION watch_ddl();
                 CREATE EVENT TRIGGER moved ON ddl_command_start WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION watch_ddl();
                 CREATE EVENT TRIGGER removed ON ddl_command_start WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION watch_ddl()",
                &[],
            ).unwrap();
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let before_close = observe(&db);
            drop(db);
            let reopened = provider.open(path);
            assert_eq!(observe(&reopened), before_close);
            reopened
        },
        |db| {
            db.sql(
                "ALTER EVENT TRIGGER moved RENAME TO renamed;
                 ALTER EVENT TRIGGER renamed DISABLE;
                 ALTER EVENT TRIGGER renamed OWNER TO saved_event_owner;
                 DROP EVENT TRIGGER removed;
                 CREATE EVENT TRIGGER added ON ddl_command_end WHEN TAG IN ('CREATE TABLE','CREATE VIEW') EXECUTE FUNCTION watch_ddl()",
                &[],
            ).unwrap();
        },
        observe,
    );
    for ((rows, events), names, fired) in [
        (
            before,
            ["kept", "moved", "removed"],
            vec!["ddl_command_end", "ddl_command_start", "ddl_command_start"],
        ),
        (
            after,
            ["added", "kept", "renamed"],
            vec!["ddl_command_end", "ddl_command_end"],
        ),
    ] {
        assert_eq!(rows.len(), names.len());
        for (row, name) in rows.iter().zip(names) {
            assert_eq!(row["name"], Value::Str(name.into()));
            assert_eq!(row["transferred"], Value::Bool(name == "renamed"));
        }
        assert_eq!(events.len(), fired.len());
        for (row, event) in events.iter().zip(fired) {
            assert_eq!(row["event"], Value::Str(event.into()));
            assert_eq!(row["tag"], Value::Str("CREATE TABLE".into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn login_event_full_and_incremental_restore_preserve_dormant_and_active_state(
    #[case] provider: Provider,
) {
    let (active, dropped) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE TABLE login_archive_log(note text);
                    CREATE FUNCTION log_login() RETURNS event_trigger LANGUAGE plpgsql AS $$
                      BEGIN INSERT INTO login_archive_log VALUES (TG_EVENT); END $$;
                    CREATE EVENT TRIGGER login_archive ON login EXECUTE FUNCTION log_login()",
                &[],
            )
            .unwrap();
            db
        },
        |db| {
            db.sql(
                "ALTER EVENT TRIGGER login_archive DISABLE; DROP EVENT TRIGGER login_archive",
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db
                .sql(
                    "SELECT dathasloginevt AS flag,
                                    (SELECT count(*) FROM pg_event_trigger) AS handlers,
                                    (SELECT count(*) FROM login_archive_log) AS calls
                               FROM pg_database WHERE datname = current_database()",
                    &[],
                )
                .unwrap();
            let row = &result.rows[0];
            if !matches!(provider, Provider::Memory) && row["handlers"] == Value::Int(1) {
                let client = db.new_session().unwrap();
                let logged = client
                    .sql("SELECT note FROM login_archive_log", &[])
                    .unwrap()
                    .rows;
                assert_eq!(logged.len(), 1);
                assert_eq!(logged[0]["note"], Value::Str("login".into()));
                client.sql("DELETE FROM login_archive_log", &[]).unwrap();
            }
            (
                row["flag"].clone(),
                row["handlers"].clone(),
                row["calls"].clone(),
            )
        },
    );
    assert_eq!(active, (Value::Bool(true), Value::Int(1), Value::Int(0)));
    assert_eq!(dropped, (Value::Bool(true), Value::Int(0), Value::Int(0)));
}
