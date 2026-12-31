//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` prepared input lifetime through DDL, rollback, planning and namespace changes.

use std::sync::Arc;
use uqa_engine::Engine;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn prepared_input_invalidation_matches_postgresql(
    #[case] provider: usize,
    #[values(0, 1, 2, 3)] fixture: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("prepared-invalidation.db");
    let engine = open(provider, &path);
    crate::pg18_oracle::verify(
        &engine,
        match fixture {
            0 => include_str!(
                "../../../../tests/parity/pg18/prepared_input_invalidation_oracle.expected.json"
            ),
            1 => include_str!(
                "../../../../tests/parity/pg18/prepared_domain_invalidation_oracle.expected.json"
            ),
            2 => {
                include_str!("../../../../tests/parity/pg18/prepared_catalog_inputs.expected.json")
            }
            3 => include_str!(
                "../../../../tests/parity/pg18/prepared_cast_domain_shadowing.expected.json"
            ),
            _ => unreachable!(),
        },
    );
}

// PostgreSQL 18.4 changes the relation size on the first ANALYZE. A
// later ANALYZE of the same population leaves the new input frozen.
#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn prepared_temporal_input_tracks_relation_measurements(
    #[case] provider: usize,
    #[values(false, true)] create_in_batch: bool,
) {
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let engine = open(provider, &directory.path().join("statistics.db"));
    let create = "CREATE TABLE stamps(mark timestamptz) WITH (autovacuum_enabled=false)";
    let prepare = "BEGIN;
                   INSERT INTO stamps VALUES(now());
                   PREPARE observed AS SELECT 'now'::timestamptz=mark AS original,
                       'now'::timestamptz=now() AS current_input FROM stamps";
    if create_in_batch {
        engine.sql(&format!("{create}; {prepare}"), &[]).unwrap();
    } else {
        engine.sql(create, &[]).unwrap();
        engine.sql(prepare, &[]).unwrap();
    }
    let probe = || {
        let rows = engine.sql("EXECUTE observed", &[]).unwrap().rows;
        assert_eq!(rows.len(), 1);
        (
            rows[0]["original"].clone(),
            rows[0]["current_input"].clone(),
        )
    };
    assert_eq!(probe(), (Value::Bool(true), Value::Bool(true)));
    engine.sql("COMMIT", &[]).unwrap();
    // In one SQL message, CREATE belongs to the transaction that
    // prepares the statement. Its commit invalidates the relation.
    assert_eq!(
        probe(),
        (Value::Bool(!create_in_batch), Value::Bool(create_in_batch))
    );
    engine.sql("ANALYZE stamps", &[]).unwrap();
    assert_eq!(probe(), (Value::Bool(false), Value::Bool(true)));
    engine.sql("ANALYZE stamps", &[]).unwrap();
    assert_eq!(probe(), (Value::Bool(false), Value::Bool(false)));
    engine.close().unwrap();
}

fn open(provider: usize, path: &std::path::Path) -> Engine {
    match provider {
        0 => Engine::new(),
        1 => Engine::open(path).unwrap(),
        2 => Engine::from_persistent_provider(Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(path).unwrap(),
        ))
        .unwrap(),
        3 => Engine::from_persistent_provider(Arc::new(
            uqa_storage_redb::RedbStorage::open(path).unwrap(),
        ))
        .unwrap(),
        _ => unreachable!(),
    }
}

#[rstest::rstest]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn prepared_inputs_follow_only_committed_peer_catalog_dependencies(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/prepared_dependency_sessions.expected.json"),
        include_str!("../../../../tests/parity/pg18/prepared_domain_peer_plans.expected.json"),
    )]
    reference: &str,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = open(provider, &directory.path().join("prepared-peer.db"));
    crate::pg18_peer::verify(&engine, reference);
}
