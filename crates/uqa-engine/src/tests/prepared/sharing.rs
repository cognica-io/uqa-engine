//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::tests::providers::Provider;
use uqa_core::Value;
use uqa_sql::{prepared::planning::PreparedPlanProvider, SQLParam};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn native_prepared_executions_share_cached_plans_until_replacement(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("shared-plans.db"));
    engine.drive_statistics_manually();
    engine
        .sql(
            "CREATE TABLE shared_rows (id integer); INSERT INTO shared_rows VALUES (1),(2),(3)",
            &[],
        )
        .unwrap();
    engine.sql(
        "BEGIN ISOLATION LEVEL REPEATABLE READ; SET plan_cache_mode=force_generic_plan; \
         PREPARE shared(integer) AS SELECT id, $1 AS marker FROM shared_rows WHERE id >= $1 ORDER BY id; \
         EXECUTE shared(1)",
        &[],
    ).unwrap();
    let retained = engine.session.prepared.read()["shared"]
        .plan
        .clone()
        .unwrap();
    assert!(retained.reserved_bytes() > 0);
    for lower in [1, 3, 2] {
        let observed = engine.lookup_prepared("shared").unwrap();
        assert!(observed.ptr_eq(&retained));
        let rows = engine
            .sql(&format!("EXECUTE shared({lower})"), &[])
            .unwrap();
        let actual = rows
            .rows
            .iter()
            .map(|row| (row["id"].clone(), row["marker"].clone()))
            .collect::<Vec<_>>();
        let expected = (lower..=3)
            .map(|id| (Value::Int(id), Value::Int(lower)))
            .collect::<Vec<_>>();
        assert_eq!(actual, expected, "{provider:?}");
        let selected = engine
            .plan_for_execution("shared", &[SQLParam::Scalar(Value::Int(lower))])
            .unwrap()
            .unwrap();
        assert!(selected.ptr_eq(&retained));
        assert!(engine.session.prepared.read()["shared"]
            .plan
            .as_ref()
            .unwrap()
            .ptr_eq(&retained));
    }
    {
        let entries = engine.session.prepared.read();
        let entry = &entries["shared"];
        assert_eq!((entry.generic_plans, entry.custom_plans), (7, 0));
    }
    engine.sql("DEALLOCATE shared; PREPARE shared(integer) AS SELECT $1 + 10 AS value; EXECUTE shared(2)", &[]).unwrap();
    let replacement = engine.session.prepared.read()["shared"]
        .plan
        .clone()
        .unwrap();
    assert!(!replacement.ptr_eq(&retained));
    assert_eq!(retained.strong_count(), 1);
    let control = engine.query_retention_control().unwrap();
    // Descriptor owners can outlive their executable and carry separate leases.
    let uqa_sql::plan::UnifiedPlan::Query(query) = retained.as_ref() else {
        panic!("prepared query")
    };
    let descriptors = (query.analyzed_output.clone(), query.analyzed_source.clone());
    let before = control.memory().used();
    let reserved = retained.reserved_bytes();
    drop(retained);
    assert_eq!(control.memory().used(), before - reserved);
    let with_descriptors = control.memory().used();
    drop(descriptors);
    assert!(control.memory().used() < with_descriptors);
    engine.sql("DEALLOCATE ALL", &[]).unwrap();
    assert_eq!(replacement.strong_count(), 1);
    engine.sql("COMMIT", &[]).unwrap();
    engine.close().unwrap();
    drop(engine);
    drop(replacement);
    assert_eq!(control.memory().used(), 0);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn relation_measurements_retire_only_the_dependent_prepared_input(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("sample"));
    db.drive_statistics_manually();
    db.sql(
        "CREATE TABLE samples (id int PRIMARY KEY); INSERT INTO samples VALUES (1);
        CREATE TABLE unrelated (id int); INSERT INTO unrelated VALUES (1)",
        &[],
    )
    .unwrap();
    // Publish the definitions before preparing. CREATE TABLE itself
    // invalidates statements that refer to its relation at commit.
    db.sql(
        "SET plan_cache_mode=force_generic_plan;
        PREPARE measured AS SELECT id FROM samples;
        PREPARE independent AS SELECT id FROM unrelated;
        EXECUTE measured; EXECUTE independent",
        &[],
    )
    .unwrap();
    let input = |name: &str| {
        let prepared = db.session.prepared.read();
        let entry = &prepared[name];
        assert!(!entry.needs_analysis, "{name} still needs analysis");
        entry.logical_plan.clone()
    };
    let old = input("measured");
    let other = input("independent");
    db.sql(
        "BEGIN; ANALYZE samples; EXECUTE measured; EXECUTE independent",
        &[],
    )
    .unwrap();
    let within = input("measured");
    assert!(!old.ptr_eq(&within));
    assert!(other.ptr_eq(&input("independent")));
    db.sql("COMMIT; EXECUTE measured; EXECUTE independent", &[])
        .unwrap();
    let fresh = input("measured");
    assert!(!within.ptr_eq(&fresh));
    assert!(!old.ptr_eq(&fresh));
    assert!(other.ptr_eq(&input("independent")));
    db.sql("ANALYZE samples; EXECUTE measured", &[]).unwrap();
    assert!(fresh.ptr_eq(&input("measured")));

    db.sql(
        "BEGIN; SAVEPOINT prior; INSERT INTO samples VALUES (2); ANALYZE samples",
        &[],
    )
    .unwrap();
    assert_eq!(db.sql("EXECUTE measured", &[]).unwrap().rows.len(), 2);
    let private = input("measured");
    assert!(!private.ptr_eq(&fresh));
    db.sql("ROLLBACK TO prior", &[]).unwrap();
    assert_eq!(db.sql("EXECUTE measured", &[]).unwrap().rows.len(), 1);
    // PostgreSQL retains in-place pg_class measurements on rollback.
    // A prepared query must still rebind against the restored snapshot.
    let size = || {
        db.sql(
            "SELECT reltuples::integer AS n FROM pg_class WHERE oid='samples'::regclass",
            &[],
        )
        .unwrap()
        .rows[0]["n"]
            .clone()
    };
    assert_eq!(size(), uqa_core::Value::Int(2));
    let restored = input("measured");
    assert!(!private.ptr_eq(&restored));
    db.sql("COMMIT; EXECUTE measured", &[]).unwrap();
    assert!(restored.ptr_eq(&input("measured")));
    db.sql(
        "BEGIN; INSERT INTO samples VALUES (3), (4); ANALYZE samples; EXECUTE measured",
        &[],
    )
    .unwrap();
    let latest = input("measured");
    assert!(!latest.ptr_eq(&restored));
    db.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(db.sql("EXECUTE measured", &[]).unwrap().rows.len(), 1);
    assert_eq!(size(), uqa_core::Value::Int(3));
    assert!(!latest.ptr_eq(&input("measured")));
    assert!(other.ptr_eq(&input("independent")));
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn peer_analysis_replans_the_bound_relation(#[case] provider: Provider) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider.open(&dir.path().join("peer"));
    db.drive_statistics_manually();
    db.sql(
        "CREATE TABLE items (id int PRIMARY KEY); INSERT INTO items VALUES (1);
        SET plan_cache_mode=force_generic_plan;
        PREPARE saved AS SELECT id FROM items; EXECUTE saved",
        &[],
    )
    .unwrap();
    let peer = db.new_session().unwrap();
    peer.drive_statistics_manually();
    db.sql("BEGIN ISOLATION LEVEL READ COMMITTED; EXECUTE saved", &[])
        .unwrap();
    let old = db.session.prepared.read()["saved"].logical_plan.clone();
    assert!(!db.session.prepared.read()["saved"].needs_analysis);
    peer.sql("ANALYZE items", &[]).unwrap();
    assert_eq!(db.sql("EXECUTE saved", &[]).unwrap().rows.len(), 1);
    assert!(!old.ptr_eq(&db.session.prepared.read()["saved"].logical_plan));
    db.sql("COMMIT", &[]).unwrap();
}
