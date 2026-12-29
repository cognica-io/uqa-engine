//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Graph and label OIDs follow the order Apache AGE 1.8 draws them from the database's counter. `PostgreSQL` 18.4 with AGE 1.8.0 assigns the offsets below, from the first table's OID, to the same statements; the extension's own objects make the absolute values differ.

use std::path::Path;

use uqa_core::Value;
use uqa_engine::Engine;

fn int(engine: &Engine, sql: &str) -> i64 {
    match super::scalar(engine, sql) {
        Value::Int(value) => value,
        other => panic!("{sql}: expected an integer, got {other:?}"),
    }
}

fn class_oid(engine: &Engine, schema: &str, name: &str) -> i64 {
    int(
        engine,
        &format!(
            "SELECT c.oid::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{schema}' AND c.relname = '{name}'"
        ),
    )
}

fn row_type(engine: &Engine, schema: &str, name: &str) -> i64 {
    int(
        engine,
        &format!(
            "SELECT c.reltype::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{schema}' AND c.relname = '{name}'"
        ),
    )
}

/// Each object with its offset from `marker_before` in `PostgreSQL` 18.4 with AGE 1.8.0.
const EXPECTED_RELATIONS: &[(&str, &str, i64)] = &[
    ("public", "marker_before", 0),
    ("social_graph", "_label_id_seq", 4),
    ("social_graph", "_ag_label_vertex_id_seq", 5),
    ("social_graph", "_ag_label_vertex", 6),
    ("social_graph", "_ag_label_edge_id_seq", 18),
    ("social_graph", "_ag_label_edge", 19),
    ("public", "marker_middle", 35),
    ("social_graph", "Person_id_seq", 38),
    ("social_graph", "Person", 39),
    ("social_graph", "KNOWS_id_seq", 52),
    ("social_graph", "KNOWS", 53),
    ("public", "marker_after", 68),
    ("social_graph", "City_id_seq", 71),
    ("social_graph", "City", 72),
    ("social_graph", "ROAD_id_seq", 85),
    ("social_graph", "ROAD", 86),
    ("public", "marker_end", 101),
];

const EXPECTED_ROW_TYPES: &[(&str, i64)] = &[
    ("_ag_label_vertex", 8),
    ("_ag_label_edge", 21),
    ("Person", 41),
    ("KNOWS", 55),
    ("City", 74),
    ("ROAD", 88),
];

fn build(engine: &Engine) {
    for sql in [
        "CREATE TABLE marker_before (x integer)",
        "SELECT ag_catalog.create_graph('social_graph')",
        "CREATE TABLE marker_middle (x integer)",
        "SELECT ag_catalog.create_vlabel('social_graph', 'Person')",
        "SELECT ag_catalog.create_elabel('social_graph', 'KNOWS')",
        "CREATE TABLE marker_after (x integer)",
        "SELECT * FROM cypher('social_graph', $$ CREATE (:City {name: 'Seoul'})-[:ROAD]->(:City {name: 'Busan'}) $$) AS (v agtype)",
        "CREATE TABLE marker_end (x integer)",
    ] {
        super::exec(engine, sql);
    }
}

fn verify(engine: &Engine) {
    for label in ["Person", "KNOWS", "_ag_label_vertex", "_ag_label_edge"] {
        verify_regclass_identity(engine, "social_graph", label);
    }
    let base = class_oid(engine, "public", "marker_before");
    for (schema, name, offset) in EXPECTED_RELATIONS {
        assert_eq!(
            class_oid(engine, schema, name) - base,
            *offset,
            "{schema}.{name}"
        );
    }
    for (name, offset) in EXPECTED_ROW_TYPES {
        assert_eq!(
            row_type(engine, "social_graph", name) - base,
            *offset,
            "{name}"
        );
    }
    let namespace = int(
        engine,
        "SELECT oid::bigint FROM pg_namespace WHERE nspname = 'social_graph'",
    );
    assert_eq!(namespace - base, 3);
    assert_eq!(
        int(
            engine,
            "SELECT graphid::bigint FROM ag_catalog.ag_graph WHERE name = 'social_graph'"
        ),
        namespace
    );
    assert_eq!(
        int(
            engine,
            "SELECT count(*) FROM ag_catalog.ag_label WHERE graph <> (SELECT graphid FROM ag_catalog.ag_graph WHERE name = 'social_graph')"
        ),
        0
    );
}

#[test]
fn graph_objects_take_oids_in_age_creation_order() {
    let engine = Engine::new();
    build(&engine);
    verify(&engine);
}

#[rstest::rstest]
#[case(0)]
#[case(1)]
#[case(2)]
fn graph_objects_keep_their_oids_across_reopen_and_rename(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("age-catalog-oids.db");
    {
        let engine = open(&database, provider);
        build(&engine);
        verify(&engine);
    }
    let engine = open(&database, provider);
    verify(&engine);
    let person = class_oid(&engine, "social_graph", "Person");
    super::exec(
        &engine,
        "SELECT ag_catalog.alter_graph('social_graph', 'RENAME', 'renamed_graph')",
    );
    verify_regclass_identity(&engine, "renamed_graph", "Person");
    assert_eq!(class_oid(&engine, "renamed_graph", "Person"), person);
    drop(engine);
    let engine = open(&database, provider);
    verify_regclass_identity(&engine, "renamed_graph", "Person");
    assert_eq!(class_oid(&engine, "renamed_graph", "Person"), person);
}

fn open(database: &Path, provider: usize) -> Engine {
    match provider {
        0 => Engine::open(database).unwrap(),
        1 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(database).unwrap(),
        ))
        .unwrap(),
        2 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_redb::RedbStorage::open(database).unwrap(),
        ))
        .unwrap(),
        _ => unreachable!(),
    }
}

fn verify_regclass_identity(engine: &Engine, graph: &str, label: &str) {
    let oid = class_oid(engine, graph, label);
    let name = format!("{graph}.\"{label}\"");
    for sql in [
        format!("SELECT to_regclass('{name}')::oid"),
        format!("SELECT '{name}'::regclass::oid"),
        format!("SELECT relation FROM ag_catalog.ag_label WHERE name = '{label}'"),
        format!("SELECT relation::oid FROM ag_catalog.ag_label WHERE name = '{label}'"),
        format!("SELECT c.oid FROM ag_catalog.ag_label l JOIN pg_class c ON l.relation = c.oid WHERE l.name = '{label}'"),
    ] {
        assert_eq!(int(engine, &sql), oid, "{sql}");
    }
}

#[test]
fn label_regclass_visibility_shadowing_rollback_and_drop_follow_pg_class() {
    use super::{assert_age_error, exec, scalar};
    let engine = Engine::new();
    exec(&engine, "SELECT ag_catalog.create_graph('label_graph')");
    exec(
        &engine,
        "SELECT ag_catalog.create_vlabel('label_graph', 'Person')",
    );
    let oid = class_oid(&engine, "label_graph", "Person");
    exec(&engine, r#"CREATE TABLE public."Person" (x integer)"#);
    let other = class_oid(&engine, "public", "Person");
    for (path, expected, visible) in [
        ("public, label_graph", r#"label_graph."Person""#, other),
        ("label_graph, public", r#""Person""#, oid),
        ("public", r#"label_graph."Person""#, other),
    ] {
        exec(&engine, &format!("SET search_path = {path}"));
        assert_eq!(
            int(&engine, r#"SELECT to_regclass('"Person"')::oid"#),
            visible
        );
        for sql in [
            format!("SELECT {oid}::oid::regclass::text"),
            "SELECT relation::text FROM ag_catalog.ag_label WHERE name = 'Person'".into(),
        ] {
            assert_eq!(scalar(&engine, &sql), Value::Str(expected.into()), "{sql}");
        }
    }
    assert_eq!(
        scalar(&engine, "SELECT to_regclass('label_graph.person')"),
        Value::Null
    );
    assert_age_error(
        &engine,
        "SELECT 'label_graph.person'::regclass",
        "42P01",
        "relation \"label_graph.person\" does not exist",
    );
    for end in ["ROLLBACK", "COMMIT"] {
        exec(&engine, "BEGIN");
        exec(
            &engine,
            "SELECT ag_catalog.drop_label('label_graph', 'Person')",
        );
        assert_eq!(
            scalar(&engine, r#"SELECT to_regclass('label_graph."Person"')"#),
            Value::Null
        );
        assert_eq!(
            scalar(&engine, &format!("SELECT {oid}::oid::regclass::text")),
            Value::Str(oid.to_string())
        );
        exec(&engine, end);
        if end == "ROLLBACK" {
            verify_regclass_identity(&engine, "label_graph", "Person");
        }
    }
    exec(
        &engine,
        "SELECT ag_catalog.create_vlabel('label_graph', 'Person')",
    );
    verify_regclass_identity(&engine, "label_graph", "Person");
    assert_ne!(class_oid(&engine, "label_graph", "Person"), oid);
}
