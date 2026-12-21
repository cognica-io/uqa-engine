//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn graph_namespaces_and_schemas_share_one_name_space() {
    let engine = Engine::new();
    exec(&engine, "SELECT create_graph('shared_ns')");
    let duplicate = engine.sql("CREATE SCHEMA shared_ns", &[]).unwrap_err();
    assert!(
        duplicate.to_string().contains("already exists"),
        "{duplicate}"
    );
    assert_eq!(
        exec(&engine, "CREATE SCHEMA IF NOT EXISTS shared_ns")
            .rows
            .len(),
        0
    );
    assert_age_error(
        &engine,
        "DROP SCHEMA shared_ns",
        "2BP01",
        "cannot drop schema shared_ns because other objects depend on it",
    );
    assert!(engine.has_graph("shared_ns").unwrap());
    exec(&engine, "DROP SCHEMA shared_ns CASCADE");
    assert!(!engine.has_graph("shared_ns").unwrap());
    let reserved = engine.sql("CREATE SCHEMA ag_catalog", &[]).unwrap_err();
    assert_eq!(reserved.sqlstate(), Some("42P06"));
    assert_eq!(
        reserved.to_string(),
        r#"schema "ag_catalog" already exists"#
    );
    let protected = engine.sql("DROP SCHEMA ag_catalog", &[]).unwrap_err();
    assert!(
        protected.to_string().contains("cannot be dropped"),
        "{protected}"
    );
    // IF EXISTS keeps skipping unknown names even with CASCADE.
    assert_eq!(
        exec(&engine, "DROP SCHEMA IF EXISTS never_created CASCADE")
            .rows
            .len(),
        0
    );
    exec(&engine, "SELECT create_graph('shared_again')");
    exec(
        &engine,
        "DROP SCHEMA IF EXISTS shared_again, never_created CASCADE",
    );
    assert!(!engine.has_graph("shared_again").unwrap());
    // Virtual and graph namespaces are visible to the session schema functions.
    exec(&engine, "SELECT create_graph('visible_ns')");
    exec(
        &engine,
        "SET search_path = ag_catalog, visible_ns, \"$user\", public",
    );
    assert_eq!(
        scalar(&engine, "SELECT current_schema()"),
        Value::Str("ag_catalog".into())
    );
    assert_eq!(
        scalar(&engine, "SELECT current_schemas(false)::text"),
        Value::Str("{ag_catalog,visible_ns,public}".into())
    );
}

#[test]
fn labels_and_renames_persist_across_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("age-catalog.db");
    {
        let engine = Engine::open(&database).unwrap();
        exec(&engine, "SELECT create_graph('durable')");
        exec(&engine, "SELECT create_vlabel('durable', 'Empty')");
        exec(&engine, "SELECT create_elabel('durable', 'LINKS')");
        exec(
            &engine,
            "SELECT * FROM cypher('durable', $$
                 CREATE (:Person {name: 'ada'})-[:LINKS]->(:Person {name: 'bob'})
             $$) AS (ignored agtype)",
        );
        exec(
            &engine,
            "SELECT alter_graph('durable', 'RENAME', 'durable2')",
        );
    }
    let engine = Engine::open(&database).unwrap();
    assert!(!engine.has_graph("durable").unwrap());
    let labels = engine.list_graph_labels("durable2").unwrap().unwrap();
    let shaped: Vec<(String, u32, LabelKind)> = labels
        .iter()
        .map(|label| (label.name.clone(), label.id, label.kind))
        .collect();
    assert_eq!(
        shaped,
        vec![
            ("_ag_label_vertex".into(), 1, LabelKind::Vertex),
            ("_ag_label_edge".into(), 2, LabelKind::Edge),
            ("Empty".into(), 3, LabelKind::Vertex),
            ("LINKS".into(), 4, LabelKind::Edge),
            ("Person".into(), 5, LabelKind::Vertex),
        ]
    );
    // The ID expression still looks up the original graph name, but
    // nextval belongs to the renamed relation even on a failed insert.
    assert_age_error(
        &engine,
        "SELECT * FROM cypher('durable2', $$ CREATE (:Empty {n: 1}) $$) AS (ignored agtype)",
        "22023",
        "label_id must be 1 .. 65535",
    );
    assert_eq!(scalar(&engine,"SELECT last_value FROM pg_sequences WHERE schemaname='durable2' AND sequencename='Empty_id_seq'"),Value::Int(1));
    assert_eq!(
        scalar(&engine, r#"SELECT count(*) FROM durable2."Empty""#),
        Value::Int(0)
    );
    exec(
        &engine,
        "SELECT alter_graph('durable2', 'RENAME', 'durable')",
    );
    exec(
        &engine,
        "SELECT * FROM cypher('durable', $$ CREATE (:Empty {n: 1}) $$) AS (ignored agtype)",
    );
    let ids = exec(
        &engine,
        "SELECT * FROM cypher('durable', $$ MATCH (n:Empty) RETURN id(n) $$) AS (id bigint)",
    );
    assert_eq!(ids.rows.len(), 1);
    assert_eq!(int(ids.rows[0].get("id")), (3_i64 << 48) | 2);
    assert_eq!(
        scalar(
            &engine,
            "SELECT count(*) FROM ag_catalog.ag_label WHERE kind = 'e'"
        ),
        Value::Int(2)
    );
}

#[test]
fn dropped_vertex_label_and_dangling_edges_persist_across_reopen() {
    age_default_label_drop::dropped_vertex_label_and_dangling_edges_persist_across_reopen();
}

#[test]
fn engine_api_exposes_the_label_catalog() {
    let engine = Engine::new();
    assert!(engine.list_graph_labels("missing").unwrap().is_none());
    engine.create_graph("api").unwrap();
    assert!(engine
        .create_graph_label("api", "Person", LabelKind::Vertex)
        .unwrap());
    assert!(!engine
        .create_graph_label("api", "Person", LabelKind::Edge)
        .unwrap());
    assert!(engine
        .create_graph_label("missing", "Person", LabelKind::Vertex)
        .is_err());
    assert!(engine.drop_graph_label("api", "Person").unwrap());
    assert!(!engine.drop_graph_label("api", "Person").unwrap());
    assert!(engine.rename_graph("api", "api2").unwrap());
    assert!(!engine.rename_graph("api", "api2").unwrap());
    engine.create_graph("api3").unwrap();
    assert!(engine.rename_graph("api2", "api3").is_err());
    assert_eq!(engine.list_graphs().unwrap(), vec!["api2", "api3"]);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn renamed_label_defaults_resolve_the_captured_graph_after_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("renamed.db");
    let db = crate::open_test_provider(provider, &path);
    exec(&db, "SELECT create_graph('orig')");
    exec(
        &db,
        "SELECT * FROM cypher('orig', $$CREATE (n:Item) RETURN id(n)$$) AS (v agtype)",
    );
    exec(&db, "SELECT alter_graph('orig','RENAME','moved')");
    let db = if provider == 0 {
        db
    } else {
        drop(db);
        crate::open_test_provider(provider, &path)
    };
    let create = "SELECT * FROM cypher('moved', $$CREATE (n:Item) RETURN id(n)$$) AS (v agtype)";
    exec(&db, "SELECT create_graph('orig')");
    assert_age_error(&db, create, "22023", "label_id must be 1 .. 65535");
    let position="SELECT last_value FROM pg_sequences WHERE schemaname='moved' AND sequencename='Item_id_seq'";
    assert_eq!(scalar(&db, position), Value::Int(2));
    exec(&db, "SELECT create_vlabel('orig','Other')");
    exec(&db, "SELECT create_vlabel('orig','Item')");
    exec(&db, create);
    assert_eq!(scalar(&db, position), Value::Int(3));
    assert_eq!(scalar(&db,"SELECT last_value FROM pg_sequences WHERE schemaname='orig' AND sequencename='Item_id_seq'"),Value::Null);
    assert_eq!(
        strings(
            &db,
            r#"SELECT id::text AS ident FROM moved."Item" ORDER BY 1"#,
            "ident"
        ),
        ["1125899906842627", "844424930131969"]
    );
    assert_eq!(
        scalar(&db, r#"SELECT COUNT(*) FROM moved."Item""#),
        Value::Int(2)
    );
}
