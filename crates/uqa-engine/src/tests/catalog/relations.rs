//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::Engine;

#[test]
fn creation_metadata_adapters_retain_actual_registry_and_session_guards() {
    let engine = Engine::new();
    let context = engine.relation_creation_context();
    let guards = [
        context.relations.tables(),
        context.relations.views(),
        context.relations.sequences(),
        context.relations.foreign_tables(),
        context.relations.indexes(),
    ];
    assert!(engine.storage.tables.try_write().is_none());
    assert!(engine.durable.views.is_locked());
    assert!(engine.durable.sequences.is_locked());
    assert!(engine.durable.foreign_catalog.is_locked());
    assert!(engine.durable.catalog_indexes.is_locked());
    drop(guards);
    assert!(engine.storage.tables.try_write().is_some());
    assert!(!engine.durable.views.is_locked());
    assert!(!engine.durable.sequences.is_locked());
    assert!(!engine.durable.foreign_catalog.is_locked());
    assert!(!engine.durable.catalog_indexes.is_locked());
    let path = context.state.search_path();
    let schemas = context.schemas.schemas();
    assert!(engine.session.state.try_write().is_none());
    assert!(engine.durable.schemas.is_locked());
    drop(schemas);
    drop(path);
    assert!(engine.session.state.try_write().is_some());
    assert!(!engine.durable.schemas.is_locked());
}

#[test]
fn sqlite_creation_preserves_ctas_collision_and_index_namespace_error_precedence() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("creation.db");
    let engine = Engine::open(&path).unwrap();
    engine.sql("CREATE ROLE reader; CREATE SCHEMA shared; CREATE SCHEMA private; CREATE TABLE shared.existing (id INTEGER); GRANT USAGE ON SCHEMA shared TO reader",&[]).unwrap();
    engine.sql("SET ROLE reader", &[]).unwrap();
    for (sql, code) in [
        ("CREATE TABLE shared.existing AS SELECT 1 AS id", "42P07"),
        ("CREATE TABLE shared.fresh AS SELECT 1 AS id", "42501"),
        ("CREATE INDEX denied_idx ON private.absent (id)", "42501"),
        ("CREATE INDEX missing_idx ON missing.absent (id)", "3F000"),
    ] {
        let error = engine.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some(code), "{sql}: {error}");
    }
    engine.sql("RESET ROLE", &[]).unwrap();
    assert!(engine.table("shared.fresh").unwrap().is_none());
    drop(engine);
    let reopened = Engine::open(&path).unwrap();
    assert!(reopened.table("shared.existing").unwrap().is_some());
    assert!(reopened.table("shared.fresh").unwrap().is_none());
}

#[test]
fn temporary_namespace_allocation_follows_validation_and_stays_session_local() {
    let directory = tempfile::tempdir().unwrap();
    let engine = Engine::open(&directory.path().join("temporary.db")).unwrap();
    assert!(!engine.temporary_namespace_allocated());
    // An ordinary schema is resolved before the temporary relation is rejected, as `RangeVarAdjustRelationPersistence` rejects it.
    let error = engine
        .sql("CREATE TEMP TABLE public.docs (a integer)", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42P16"));
    assert!(!engine.temporary_namespace_allocated());
    engine
        .sql("CREATE TEMP TABLE pg_temp.docs (a integer)", &[])
        .unwrap();
    assert!(engine.temporary_namespace_allocated());
    assert!(engine
        .table(&format!("{}.docs", engine.temporary_schema_name()))
        .unwrap()
        .is_some());
    let sibling = engine.new_session().unwrap();
    assert!(!sibling.temporary_namespace_allocated());
    assert_ne!(
        engine.temporary_schema_name(),
        sibling.temporary_schema_name()
    );
}

#[test]
fn policy_drop_uses_the_bound_relation_kind_before_if_exists() {
    let db = Engine::new();
    db.sql(
        "CREATE SCHEMA local_data;
         CREATE SCHEMA partition_data;
         CREATE TABLE local_data.entries (n integer);
         CREATE TABLE partition_data.entries (n integer) PARTITION BY RANGE (n);
         CREATE INDEX entry_key ON local_data.entries(n);
         CREATE INDEX entry_key ON partition_data.entries(n);
         CREATE TYPE local_data.entry_value AS (n integer);
         CREATE VIEW local_data.entry_view AS SELECT n FROM local_data.entries;
         CREATE POLICY visible ON local_data.entries USING (n > 0);
         SET search_path = partition_data, local_data",
        &[],
    )
    .unwrap();
    for (target, name, plural) in [
        ("entry_key", "entry_key", "partitioned indexes"),
        ("local_data.entry_key", "entry_key", "indexes"),
        ("local_data.entry_value", "entry_value", "composite types"),
    ] {
        for modifier in ["", "IF EXISTS "] {
            let sql = format!("DROP POLICY {modifier}visible ON {target}");
            let error = db.sql(&sql, &[]).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42809"), "{sql}");
            assert_eq!(
                error.primary().to_string(),
                format!("cannot open relation \"{name}\""),
                "{sql}"
            );
            assert_eq!(
                error.detail(),
                Some(format!("This operation is not supported for {plural}.").as_str()),
                "{sql}"
            );
            assert_eq!(error.hint(), None);
        }
    }
    db.sql(
        "DROP POLICY IF EXISTS visible ON local_data.entry_view",
        &[],
    )
    .unwrap();
    assert_eq!(
        db.sql(
            "SELECT policyname FROM pg_policies WHERE schemaname = 'local_data'",
            &[]
        )
        .unwrap()
        .rows
        .len(),
        1
    );
    db.sql("DROP POLICY visible ON local_data.entries", &[])
        .unwrap();
}

#[test]
fn table_access_diagnostics_keep_the_index_partitioning() {
    let db = Engine::new();
    db.sql(
        "CREATE SCHEMA scoped;
         CREATE TABLE scoped.entries (n integer) PARTITION BY RANGE (n);
         CREATE INDEX entry_key ON scoped.entries(n);
         CREATE SEQUENCE scoped.ids;
         CREATE FUNCTION scoped.touch() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NEW; END'",
        &[],
    ).unwrap();
    for sql in [
        "SELECT nextval('scoped.entry_key'::regclass)",
        "CREATE INDEX rejected ON scoped.entry_key(n)",
        "CREATE TABLE rejected() INHERITS (scoped.entry_key)",
        "CREATE RULE rejected AS ON DELETE TO scoped.entry_key DO NOTHING",
        "CREATE TRIGGER rejected BEFORE INSERT ON scoped.entry_key FOR EACH ROW EXECUTE FUNCTION scoped.touch()",
        "ALTER SEQUENCE scoped.ids OWNED BY scoped.entry_key.n",
        "LOCK TABLE scoped.entry_key IN ACCESS SHARE MODE",
    ] {
        db.sql("BEGIN", &[]).unwrap();
        let error = db.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42809"), "{sql}");
        assert_eq!(error.detail(), Some("This operation is not supported for partitioned indexes."), "{sql}");
        db.sql("ROLLBACK", &[]).unwrap();
    }
}
