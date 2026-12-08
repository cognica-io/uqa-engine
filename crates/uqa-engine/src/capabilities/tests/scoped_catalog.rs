//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Runtime catalog readers reuse their selected inputs without freezing mutable session state.

use super::{query_scope, Engine, EngineHook, ScopedEngineHook, CATALOG_CAPTURES};
use std::sync::Arc;

use uqa_core::Value;
use uqa_sql::{ast::FunctionBinding, expr::composites::CompositeTypeCatalog};
use uqa_sql::{routines::resolution::RoutineOverloadCatalog, ColumnType};

fn lower_binding() -> FunctionBinding {
    FunctionBinding {
        name: "pg_catalog.lower".into(),
        argument_types: vec!["text".into()],
        builtin: true,
        object_id: None,
        builtin_oid: uqa_sql::catalog::builtin_routines::declaration_oid(
            "lower",
            &["text".into()],
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .unwrap(),
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    }
}

#[test]
fn predicate_placement_uses_the_catalog_and_namespace_selected_by_the_statement() {
    let engine = Engine::new();
    engine.sql("CREATE SCHEMA selected; CREATE TABLE selected.items(id integer); SET search_path = selected", &[]).unwrap();
    let scope = query_scope::new_for_statement(&engine, None).unwrap();
    let uqa_sql::plan::UnifiedPlan::Query(query) = uqa_sql::plan::UnifiedPlan::lower(
        uqa_sql::compile("SELECT v.id FROM items v WHERE v.id > 1")
            .unwrap()
            .remove(0),
    ) else {
        panic!("expected query")
    };
    let uqa_sql::plan::RelationalPlan::QueryBlock(block) = &query.root else {
        panic!("expected query block")
    };
    let source = block.from.as_ref().unwrap();
    let filters = || {
        super::super::query_planning::qualifier_filters_for_stmt(&engine, block, source, &scope)
            .unwrap()
    };
    let original = filters();
    engine
        .sql(
            "CREATE SCHEMA later; CREATE TABLE later.items(other text); SET search_path = later",
            &[],
        )
        .unwrap();
    CATALOG_CAPTURES.set(0);
    for _ in 0..8 {
        let selected = filters();
        assert_eq!(selected, original);
        super::super::query_planning::final_filter_after_qualifier_pushdown(
            &engine,
            block,
            source,
            selected.as_ref(),
            &scope,
        )
        .unwrap();
        super::super::query_planning::cte_output_filters(&engine, &query, &scope).unwrap();
    }
    assert_eq!(CATALOG_CAPTURES.get(), 0);
}

#[test]
fn scoped_collation_lookup_keeps_catalog_permissions_without_recapturing() {
    use uqa_sql::FunctionTypeResolver;
    let engine = Engine::new();
    engine
        .sql(
            "CREATE SCHEMA collate_private; CREATE ROLE collate_reader",
            &[],
        )
        .unwrap();
    for (role, private_state) in [("uqa", "42704"), ("collate_reader", "42501")] {
        engine.sql(&format!("SET ROLE {role}"), &[]).unwrap();
        let scope = query_scope::new_for_current_routine(&engine).unwrap();
        let hook = ScopedEngineHook::new(&engine, &scope);
        scope.catalog_read_view().unwrap();
        for resolver in [&engine as &dyn FunctionTypeResolver, &hook] {
            assert_eq!(resolver.resolve_collation_name("\"C\"").unwrap(), Some(950));
            let error = resolver
                .resolve_collation_name("collate_private.\"C\"")
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some(private_state));
            assert_eq!(
                resolver
                    .resolve_collation_name("collate_missing.\"C\"")
                    .unwrap_err()
                    .sqlstate(),
                Some("3F000")
            );
        }
        CATALOG_CAPTURES.set(0);
        for _ in 0..16 {
            assert_eq!(
                hook.resolve_collation_name("pg_catalog.\"C\"").unwrap(),
                Some(950)
            );
            assert_eq!(hook.resolve_collation_name("\"POSIX\"").unwrap(), Some(951));
        }
        assert_eq!(CATALOG_CAPTURES.get(), 0, "{role}");
    }
}

#[test]
fn scoped_permissions_and_overloads_reuse_catalog_inputs() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE DOMAIN amount AS integer; CREATE TABLE items (id amount)",
            &[],
        )
        .unwrap();
    let scope = query_scope::new_for_current_routine(&engine).unwrap();
    let hook = ScopedEngineHook::new(&engine, &scope);
    let domains = scope.catalog_read_view().unwrap().domain_snapshot();
    let binding = lower_binding();
    CATALOG_CAPTURES.set(0);
    for _ in 0..16 {
        hook.require_builtin_execute(&binding).unwrap();
        let current = engine.routine_type_snapshot();
        assert!(uqa_core::memory::RetainedValue::ptr_eq(&domains, &current));
    }
    assert_eq!(CATALOG_CAPTURES.get(), 0);
}

#[rstest::rstest]
#[case::memory(false)]
#[case::sqlite(true)]
fn scalar_catalog_captures_do_not_grow_with_rows(#[case] persistent: bool) {
    let directory = tempfile::tempdir().unwrap();
    let engine = if persistent {
        Engine::open(&directory.path().join("catalog.db")).unwrap()
    } else {
        Engine::new()
    };
    super::catalog_capture::pause_automatic_statistics(&engine);
    engine.sql("CREATE TABLE items (id integer, note text); INSERT INTO items SELECT i, 'PAYLOAD' FROM generate_series(1, 9) AS g(i)", &[]).unwrap();
    for expression in [
        "lower(note)",
        "current_schema()",
        "current_schemas(false)",
        "to_regclass(note)",
        "to_regtype('integer')",
        "format_type(23, NULL)",
        "has_type_privilege('integer', 'USAGE')",
    ] {
        let captures = [1, 9].map(|rows| {
            engine.clear_regtype_output_cache();
            CATALOG_CAPTURES.set(0);
            let result = engine
                .sql(
                    &format!("SELECT {expression} AS value FROM items WHERE id <= {rows}"),
                    &[],
                )
                .unwrap();
            let count = CATALOG_CAPTURES.get();
            assert_eq!(result.rows.len(), rows);
            assert!(result
                .rows
                .iter()
                .all(|row| row["value"] == result.rows[0]["value"]));
            if expression == "lower(note)" {
                assert_eq!(result.rows[0]["value"], Value::Str("payload".into()));
            }
            count
        });
        assert!(
            captures[1] <= captures[0],
            "{expression}: captures grew with rows: {captures:?}"
        );
    }
}

#[rstest::rstest]
#[case::memory(false)]
#[case::sqlite(true)]
fn view_catalog_captures_do_not_grow_with_unrelated_views(#[case] persistent: bool) {
    let captures = [1, 4].map(|views| {
        let directory = tempfile::tempdir().unwrap();
        let engine = if persistent {
            Engine::open(&directory.path().join("catalog.db")).unwrap()
        } else {
            Engine::new()
        };
        super::catalog_capture::pause_automatic_statistics(&engine);
        engine.sql("CREATE TABLE items (id integer, note text, active boolean)", &[]).unwrap();
        for view in 0..views {
            engine.sql(&format!("CREATE VIEW item_view_{view} AS SELECT * FROM items"), &[]).unwrap();
        }
        CATALOG_CAPTURES.set(0);
        let result = engine.sql("SELECT column_name, is_updatable FROM information_schema.columns WHERE table_name = 'items' ORDER BY ordinal_position", &[]).unwrap();
        let count = CATALOG_CAPTURES.get();
        assert_eq!(result.rows.len(), 3);
        for (row, name) in result.rows.iter().zip(["id", "note", "active"]) {
            assert_eq!(row["column_name"], Value::Str(name.into()));
            assert_eq!(row["is_updatable"], Value::Str("YES".into()));
        }
        count
    });
    assert!(
        captures[1] <= captures[0],
        "captures grew with views: {captures:?}"
    );
}

#[test]
fn scoped_relation_descriptors_reuse_the_selected_generation() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE items (id integer); CREATE VIEW item_view AS SELECT id FROM items",
            &[],
        )
        .unwrap();
    let scope = query_scope::new_for_current_routine(&engine).unwrap();
    let hook = ScopedEngineHook::new(&engine, &scope);
    for name in ["items", "item_view"] {
        let Some(ColumnType::Composite(ref ty)) = hook.resolve_type_name(name).unwrap() else {
            panic!("expected relation type");
        };
        CATALOG_CAPTURES.set(0);
        let descriptor = hook.composite_type(ty.oid).unwrap().unwrap();
        for _ in 0..16 {
            assert!(Arc::ptr_eq(
                &descriptor,
                &hook.composite_type(ty.oid).unwrap().unwrap()
            ));
            assert!(hook.composite_type(u32::MAX).unwrap().is_none());
        }
        assert_eq!(descriptor.attributes.len(), 1);
        assert_eq!(descriptor.attributes[0].name, "id");
        assert_eq!(CATALOG_CAPTURES.get(), 0);
    }
}

#[test]
fn scoped_runtime_catalog_observes_private_ddl_acl_and_rollback() {
    let engine = Engine::new();
    engine.sql("CREATE ROLE reader; CREATE DOMAIN amount AS integer; CREATE TABLE items (id integer); SET search_path = pending, public", &[]).unwrap();
    let scope = query_scope::new_for_current_routine(&engine).unwrap();
    let hook = ScopedEngineHook::new(&engine, &scope);
    let binding = lower_binding();
    let original = hook.resolve_regtype_input("amount").unwrap();
    assert_eq!(hook.current_schema().unwrap().as_deref(), Some("public"));
    engine.sql("BEGIN; CREATE SCHEMA pending; DROP DOMAIN amount; CREATE DOMAIN amount AS text; REVOKE EXECUTE ON FUNCTION lower(text) FROM PUBLIC; SET ROLE reader", &[]).unwrap();
    assert_eq!(
        hook.require_builtin_execute(&binding)
            .unwrap_err()
            .sqlstate(),
        Some("42501")
    );
    engine.sql("RESET ROLE", &[]).unwrap();
    assert_ne!(hook.resolve_regtype_input("amount").unwrap(), original);
    assert_eq!(hook.current_schema().unwrap().as_deref(), Some("pending"));
    engine.sql("ROLLBACK; SET ROLE reader", &[]).unwrap();
    hook.require_builtin_execute(&binding).unwrap();
    assert_eq!(hook.resolve_regtype_input("amount").unwrap(), original);
    assert_eq!(hook.current_schema().unwrap().as_deref(), Some("public"));
}

#[test]
fn scoped_runtime_catalog_keeps_the_portal_generation() {
    let mut engine = Engine::new();
    engine
        .sql(
            "CREATE DOMAIN amount AS integer; CREATE TABLE items (id integer)",
            &[],
        )
        .unwrap();
    let retained = Arc::new(crate::session::RetainedCatalogSnapshot {
        durable: engine.durable.snapshot(),
        read_view: engine.catalog_read_view(),
    });
    let domains = retained.read_view.domain_snapshot();
    let original = engine.resolve_regtype_input("amount").unwrap();
    engine.sql("DROP DOMAIN amount; CREATE DOMAIN amount AS text; ALTER TABLE items ADD COLUMN later text", &[]).unwrap();
    engine.query_catalog_snapshot = Some(retained);
    let scope = query_scope::new_for_current_routine(&engine).unwrap();
    let hook = ScopedEngineHook::new(&engine, &scope);
    CATALOG_CAPTURES.set(0);
    assert_eq!(hook.resolve_regtype_input("amount").unwrap(), original);
    assert!(uqa_core::memory::RetainedValue::ptr_eq(
        &domains,
        &engine.routine_type_snapshot()
    ));
    let Some(ColumnType::Composite(ref ty)) = hook.resolve_type_name("items").unwrap() else {
        panic!("expected relation type");
    };
    assert_eq!(
        hook.composite_type(ty.oid)
            .unwrap()
            .unwrap()
            .attributes
            .len(),
        1
    );
    assert_eq!(CATALOG_CAPTURES.get(), 0);
}

#[test]
fn scoped_catalog_scalars_see_nested_volatile_commands() {
    let engine = Engine::new();
    engine.sql("CREATE FUNCTION nested_catalog_change(i integer) RETURNS integer VOLATILE LANGUAGE plpgsql AS $$BEGIN IF i = 1 THEN EXECUTE 'CREATE SCHEMA scoped_callbacks_new'; PERFORM set_config('search_path', 'scoped_callbacks_new, public', false); END IF; RETURN i; END$$", &[]).unwrap();
    let result = engine.sql("SELECT nested_catalog_change(i) AS id, current_schema() AS schema FROM generate_series(1, 2) AS g(i)", &[]).unwrap();
    // PostgreSQL 18.4 in Docker returns the newly created schema for both rows.
    assert_eq!(result.rows.len(), 2);
    for (row, id) in result.rows.iter().zip([1, 2]) {
        assert_eq!(row["id"], Value::Int(id));
        assert_eq!(row["schema"], Value::Str("scoped_callbacks_new".into()));
    }
}

#[test]
fn runtime_catalog_does_not_mistake_an_older_scope_for_the_current_revision() {
    let engine = Engine::new();
    engine
        .sql("SET search_path = pending, public", &[])
        .unwrap();
    let scope = query_scope::new_for_current_routine(&engine).unwrap();
    engine.sql("CREATE SCHEMA pending", &[]).unwrap();
    let hook = ScopedEngineHook::new(&engine, &scope);
    assert_eq!(hook.current_schema().unwrap().as_deref(), Some("pending"));
    CATALOG_CAPTURES.set(0);
    for _ in 0..16 {
        assert_eq!(hook.current_schema().unwrap().as_deref(), Some("pending"));
    }
    assert_eq!(CATALOG_CAPTURES.get(), 0);
}

#[test]
fn scoped_runtime_catalog_refreshes_peer_ddl_in_each_isolation_level() {
    for provider in 0..3 {
        for isolation in ["READ COMMITTED", "REPEATABLE READ", "SERIALIZABLE"] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("scoped.db");
            let engine = match provider {
                0 => Engine::open(&path).unwrap(),
                1 => Engine::from_persistent_provider(Arc::new(
                    uqa_storage_sqlite::SQLiteKeyValueStorage::open(&path).unwrap(),
                ))
                .unwrap(),
                _ => Engine::from_persistent_provider(Arc::new(
                    uqa_storage_redb::RedbStorage::open(&path).unwrap(),
                ))
                .unwrap(),
            };
            engine
                .sql(
                    "CREATE TABLE items (id integer); INSERT INTO items VALUES (1)",
                    &[],
                )
                .unwrap();
            let peer = engine.new_session().unwrap();
            engine.sql(&format!("BEGIN ISOLATION LEVEL {isolation}; SELECT * FROM items; SET LOCAL search_path = pending, public"), &[]).unwrap();
            let scope = query_scope::new_for_current_routine(&engine).unwrap();
            let hook = ScopedEngineHook::new(&engine, &scope);
            assert_eq!(hook.current_schema().unwrap().as_deref(), Some("public"));
            peer.sql("CREATE SCHEMA pending", &[]).unwrap();
            // PostgreSQL 18.4 observes peer DDL at the next SQL command in all three isolation levels.
            engine.sql("SELECT 1", &[]).unwrap();
            assert_eq!(
                hook.current_schema().unwrap().as_deref(),
                Some("pending"),
                "{provider}: {isolation}"
            );
            engine.sql("ROLLBACK", &[]).unwrap();
        }
    }
}

#[test]
fn native_cast_descriptors_keep_qualified_identity_and_live_domain_checks() {
    use uqa_core::memory::ProductionControl;
    use uqa_sql::expr::cast_value_with_scoped_resolution;
    let engine = Engine::new();
    engine.sql("CREATE DOMAIN public.amount AS integer CHECK (VALUE > 0); CREATE SCHEMA other_types; CREATE DOMAIN other_types.amount AS integer CHECK (VALUE < 0)", &[]).unwrap();
    let scope = query_scope::new_for_current_routine(&engine).unwrap();
    let hook = ScopedEngineHook::new(&engine, &scope);
    let control = ProductionControl::uncontrolled();
    let first = cast_value_with_scoped_resolution(
        &Value::Int(1),
        Some("pg_catalog.int4"),
        "public.amount",
        Some(&hook),
        &control,
    )
    .unwrap();
    assert_eq!(*first.value, Value::Int(1));
    let retained = first.catalog.unwrap();
    engine
        .sql("SET search_path = other_types, public", &[])
        .unwrap();
    assert_eq!(
        *retained
            .evaluate(
                &Value::Int(2),
                Some("pg_catalog.int4"),
                "public.amount",
                Some(&hook),
                &control
            )
            .unwrap()
            .unwrap(),
        Value::Int(2)
    );
    assert_eq!(
        retained
            .evaluate(
                &Value::Int(-1),
                Some("pg_catalog.int4"),
                "public.amount",
                Some(&hook),
                &control
            )
            .unwrap()
            .unwrap_err()
            .sqlstate(),
        Some("23514")
    );
    let unqualified = cast_value_with_scoped_resolution(
        &Value::Int(-1),
        Some("pg_catalog.int4"),
        "amount",
        Some(&hook),
        &control,
    )
    .unwrap();
    assert_eq!(*unqualified.value, Value::Int(-1));
    assert!(unqualified.catalog.is_none());
    let new_scope = query_scope::new_for_current_routine(&engine).unwrap();
    let new_hook = ScopedEngineHook::new(&engine, &new_scope);
    assert!(retained
        .evaluate(
            &Value::Int(3),
            Some("pg_catalog.int4"),
            "public.amount",
            Some(&new_hook),
            &control
        )
        .is_none());
}
