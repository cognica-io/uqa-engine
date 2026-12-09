//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live `PostgreSQL` 18.4 evidence for `pg_get_ruledef` and `pg_get_triggerdef`: rules as `make_ruledef` prints them and trigger conditions as `get_rule_expr` prints them, in both forms, with constants spelled through the catalog after `ALTER TYPE ... RENAME VALUE` and `ALTER TABLE ... RENAME COLUMN`, and the rules and triggers still firing.

use uqa_engine::Engine;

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
