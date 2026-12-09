//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live `PostgreSQL` 18.4 evidence for `pg_get_ruledef` and `pg_get_triggerdef`: rules as `make_ruledef` prints them and trigger conditions as `get_rule_expr` prints them, in both forms, with constants spelled through the catalog after `ALTER TYPE ... RENAME VALUE` and `ALTER TABLE ... RENAME COLUMN`, and the rules and triggers still firing.

use uqa_engine::Engine;

#[path = "event_definitions/login.rs"]
mod login;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn trigger_handler_types_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("handlers"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/trigger_handler_types_oracle.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn database_event_triggers_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("event_triggers"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/event_trigger_catalog_oracle.expected.json"),
    );
}

const OBSERVE_EVENTS: &str = "SELECT oid, evtname::text AS name, evtenabled::text AS mode FROM pg_event_trigger ORDER BY evtname";

fn observe(db: &Engine) -> Vec<uqa_sql::ResultRow> {
    db.sql(OBSERVE_EVENTS, &[]).unwrap().rows
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn event_trigger_changes_follow_the_readers_transaction_snapshot(#[case] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let writer = crate::open_test_provider(provider, &directory.path().join("events"));
    let reader = writer.new_session().unwrap();
    let log_count = || {
        reader
            .sql("SELECT count(*) AS n FROM iso_log", &[])
            .unwrap()
            .rows[0]["n"]
            .clone()
    };
    writer.sql("CREATE TABLE iso_log(v int); CREATE FUNCTION iso_handler() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO iso_log VALUES (1); END $$", &[]).unwrap();
    writer.sql("BEGIN; CREATE EVENT TRIGGER iso_start ON ddl_command_start WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION iso_handler()", &[]).unwrap();
    let original = observe(&writer);
    assert_eq!(original.len(), 1);
    assert_eq!(original[0]["name"], Value::Str("iso_start".into()));
    assert_eq!(original[0]["mode"], Value::Str("O".into()));
    assert!(observe(&reader).is_empty());
    let rename = "ALTER EVENT TRIGGER iso_start RENAME TO iso_changed; ALTER EVENT TRIGGER iso_changed DISABLE";
    writer.sql("SAVEPOINT original", &[]).unwrap();
    writer.sql(rename, &[]).unwrap();
    let changed = observe(&writer);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["name"], Value::Str("iso_changed".into()));
    assert_eq!(changed[0]["mode"], Value::Str("D".into()));
    assert_eq!(changed[0]["oid"], original[0]["oid"]);
    assert!(observe(&reader).is_empty());
    writer.sql("ROLLBACK TO original; COMMIT", &[]).unwrap();
    reader
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    assert_eq!(observe(&reader), original);
    writer.sql(rename, &[]).unwrap();
    assert_eq!(observe(&writer), changed);
    assert_eq!(observe(&reader), original);
    reader.sql("CREATE TABLE iso_during(v int)", &[]).unwrap();
    assert_eq!(log_count(), Value::Int(0));
    reader.sql("SAVEPOINT own; CREATE EVENT TRIGGER iso_private ON ddl_command_start WHEN TAG IN ('CREATE TABLE') EXECUTE FUNCTION iso_handler()", &[]).unwrap();
    let with_private = observe(&reader);
    assert_eq!(with_private.len(), 2);
    assert_eq!(with_private[0]["name"], Value::Str("iso_private".into()));
    assert_eq!(with_private[0]["mode"], Value::Str("O".into()));
    assert_eq!(with_private[1], original[0]);
    assert_eq!(observe(&writer), changed);
    reader
        .sql("CREATE TABLE iso_with_local(v int)", &[])
        .unwrap();
    assert_eq!(log_count(), Value::Int(1));
    reader.sql("ROLLBACK TO own", &[]).unwrap();
    assert_eq!(observe(&reader), original);
    assert_eq!(log_count(), Value::Int(0));
    reader.sql("COMMIT", &[]).unwrap();
    assert_eq!(observe(&reader), changed);
    writer
        .sql("BEGIN; DROP EVENT TRIGGER iso_changed", &[])
        .unwrap();
    assert!(observe(&writer).is_empty());
    assert_eq!(observe(&reader), changed);
    writer.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(observe(&writer), changed);
    reader
        .sql(
            &format!("BEGIN; DECLARE before_drop CURSOR FOR {OBSERVE_EVENTS}"),
            &[],
        )
        .unwrap();
    writer.sql("DROP EVENT TRIGGER iso_changed", &[]).unwrap();
    assert_eq!(
        reader.sql("FETCH ALL FROM before_drop", &[]).unwrap().rows,
        changed
    );
    assert!(observe(&reader).is_empty());
    reader.sql("COMMIT", &[]).unwrap();

    check_reused_name_and_concurrent_updates(&writer, &reader);
}

fn check_reused_name_and_concurrent_updates(writer: &Engine, reader: &Engine) {
    use uqa_core::Value;
    writer
        .sql(
            "CREATE EVENT TRIGGER reuse_name ON ddl_command_end EXECUTE FUNCTION iso_handler()",
            &[],
        )
        .unwrap();
    reader
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    let first = observe(reader);
    writer
        .sql("ALTER EVENT TRIGGER reuse_name RENAME TO moved_name", &[])
        .unwrap();
    reader
        .sql(
            "CREATE EVENT TRIGGER reuse_name ON ddl_command_end EXECUTE FUNCTION iso_handler()",
            &[],
        )
        .unwrap();
    let duplicates = observe(reader);
    assert_eq!(duplicates.len(), 2);
    assert!(duplicates.contains(&first[0]));
    assert!(duplicates.iter().all(|row| row["name"] == first[0]["name"]));
    assert_ne!(duplicates[0]["oid"], duplicates[1]["oid"]);
    reader.sql("ROLLBACK", &[]).unwrap();

    reader
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    let before = observe(reader);
    writer
        .sql("ALTER EVENT TRIGGER moved_name DISABLE", &[])
        .unwrap();
    reader
        .sql("ALTER EVENT TRIGGER moved_name ENABLE ALWAYS", &[])
        .unwrap();
    let versions = observe(reader);
    assert_eq!(versions.len(), 2);
    assert!(versions.contains(&before[0]));
    assert!(versions.iter().all(|row| row["oid"] == before[0]["oid"]));
    assert!(versions
        .iter()
        .any(|row| row["mode"] == Value::Str("A".into())));
    reader.sql("ROLLBACK", &[]).unwrap();
}

fn verify_event_definitions(engine: &Engine) {
    crate::pg18_oracle::verify(
        engine,
        include_str!("../../../../tests/parity/pg18/event_definition_oracle.expected.json"),
    );
}

#[test]
fn event_definitions_match_postgresql_memory() {
    verify_event_definitions(&Engine::new());
}

#[test]
fn event_definitions_match_postgresql_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    verify_event_definitions(
        &Engine::open(&directory.path().join("event_definitions.db")).unwrap(),
    );
}

#[test]
fn event_definitions_match_postgresql_sqlite_key_value() {
    let directory = tempfile::tempdir().unwrap();
    verify_event_definitions(
        &Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(
                &directory.path().join("event_definitions.db"),
            )
            .unwrap(),
        ))
        .unwrap(),
    );
}

#[test]
fn event_definitions_match_postgresql_redb() {
    let directory = tempfile::tempdir().unwrap();
    verify_event_definitions(
        &Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_redb::RedbStorage::open(directory.path().join("event_definitions.redb"))
                .unwrap(),
        ))
        .unwrap(),
    );
}
