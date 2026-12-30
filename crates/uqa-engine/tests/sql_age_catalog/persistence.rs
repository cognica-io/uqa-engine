//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;

#[test]
fn explicit_variadic_maps_use_the_bound_element_type() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(0, &dir.path().join("map.db"));
    exec(&db, "SET search_path=ag_catalog,public");
    for (array, expected) in [
        ("ARRAY[1,2]", r#"{"1": 2}"#),
        ("ARRAY[]::text[]", "{}"),
        (
            "ARRAY[['k','value'],['foo','bar']]",
            r#"{"k": "value", "foo": "bar"}"#,
        ),
        (
            r#"ARRAY['"k"'::agtype,'[1,2]'::agtype]"#,
            r#"{"k": [1, 2]}"#,
        ),
    ] {
        assert_eq!(
            scalar(&db, &format!("SELECT agtype_build_map(VARIADIC {array})")),
            Value::Str(expected.into()),
            "{array}"
        );
    }
    assert_eq!(
        scalar(
            &db,
            "SELECT agtype_build_map(VARIADIC NULL::text[]) IS NULL"
        ),
        Value::Bool(true)
    );
    assert_age_error(
        &db,
        "SELECT agtype_build_map(VARIADIC ARRAY['k'])",
        "22023",
        "argument list must have been even number of elements",
    );
}

#[test]
fn maps_use_the_current_enum_labels_in_keys_values_and_arrays() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(0, &dir.path().join("map.db"));
    exec(&db, "SET search_path=ag_catalog,public");
    exec(
        &db,
        r#"CREATE TYPE public.mood AS ENUM ('happy','sad','a"b')"#,
    );
    assert_eq!(
        scalar(&db, "SELECT ag_catalog.agtype_build_map('happy'::mood, 1)"),
        Value::Str(r#"{"happy": 1}"#.into())
    );
    exec(&db, "ALTER TYPE mood RENAME VALUE 'happy' TO 'cheerful'");
    for (args, expected) in [
        ("'cheerful'::mood,'sad'::mood", r#"{"cheerful": "sad"}"#),
        (
            r#"'v',ARRAY['a"b','cheerful']::mood[]"#,
            r#"{"v": ["a\"b", "cheerful"]}"#,
        ),
        (
            "VARIADIC ARRAY['sad','cheerful']::mood[]",
            r#"{"sad": "cheerful"}"#,
        ),
    ] {
        assert_eq!(
            scalar(&db, &format!("SELECT agtype_build_map({args})")),
            Value::Str(expected.into()),
            "{args}"
        );
    }
}

#[test]
fn graph_namespaces_and_schemas_share_one_name_space() {
    let engine = Engine::new();
    exec(&engine, "SELECT ag_catalog.create_graph('shared_ns')");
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
    exec(&engine, "SELECT ag_catalog.create_graph('shared_again')");
    exec(
        &engine,
        "DROP SCHEMA IF EXISTS shared_again, never_created CASCADE",
    );
    assert!(!engine.has_graph("shared_again").unwrap());
    // Virtual and graph namespaces are visible to the session schema functions.
    exec(&engine, "SELECT ag_catalog.create_graph('visible_ns')");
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
        exec(&engine, "SELECT ag_catalog.create_graph('durable')");
        exec(
            &engine,
            "SELECT ag_catalog.create_vlabel('durable', 'Empty')",
        );
        exec(
            &engine,
            "SELECT ag_catalog.create_elabel('durable', 'LINKS')",
        );
        exec(
            &engine,
            "SELECT * FROM cypher('durable', $$
                 CREATE (:Person {name: 'ada'})-[:LINKS]->(:Person {name: 'bob'})
             $$) AS (ignored agtype)",
        );
        exec(
            &engine,
            "SELECT ag_catalog.alter_graph('durable', 'RENAME', 'durable2')",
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
        "SELECT ag_catalog.alter_graph('durable2', 'RENAME', 'durable')",
    );
    exec(
        &engine,
        "SELECT * FROM cypher('durable', $$ CREATE (:Empty {n: 1}) $$) AS (ignored agtype)",
    );
    let ids = exec(
        &engine,
        "SELECT * FROM cypher('durable', $$ MATCH (n:Empty) RETURN id(n) $$) AS (id graphid)",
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
    exec(&db, "SELECT ag_catalog.create_graph('orig')");
    exec(
        &db,
        "SELECT * FROM cypher('orig', $$CREATE (n:Item) RETURN id(n)$$) AS (v agtype)",
    );
    exec(
        &db,
        "SELECT ag_catalog.alter_graph('orig','RENAME','moved')",
    );
    let db = if provider == 0 {
        db
    } else {
        drop(db);
        crate::open_test_provider(provider, &path)
    };
    let create = "SELECT * FROM cypher('moved', $$CREATE (n:Item) RETURN id(n)$$) AS (v agtype)";
    exec(&db, "SELECT ag_catalog.create_graph('orig')");
    assert_age_error(&db, create, "22023", "label_id must be 1 .. 65535");
    let position="SELECT last_value FROM pg_sequences WHERE schemaname='moved' AND sequencename='Item_id_seq'";
    assert_eq!(scalar(&db, position), Value::Int(2));
    exec(&db, "SELECT ag_catalog.create_vlabel('orig','Other')");
    exec(&db, "SELECT ag_catalog.create_vlabel('orig','Item')");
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

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn graph_defaults_and_matched_ids_keep_their_selected_types(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &dir.path().join("typed.db"));
    exec(&db, "SET search_path=ag_catalog,public");
    exec(&db, "SELECT create_graph('typed')");
    let created = scalar(
        &db,
        "SELECT * FROM cypher('typed', $$CREATE (n:Item {k:7}) RETURN id(n)$$) AS (v bigint)",
    );
    let identity = "ag_catalog._graphid(ag_catalog._label_id('typed','Item'),1)";
    assert_eq!(scalar(&db, &format!("SELECT {identity}")), created);
    assert_eq!(scalar(&db,"SELECT * FROM cypher('typed', $$MATCH (n:Item) WITH id(n) AS x RETURN x$$) AS (v graphid)"),created);
    assert_eq!(
        scalar(
            &db,
            "SELECT * FROM cypher('typed', $$MATCH (n:Item) RETURN n.k$$) AS (v bigint)"
        ),
        Value::Int(7)
    );
    for tail in ["", " LIMIT 0"] {
        assert_age_error(&db,&format!("SELECT * FROM cypher('typed', $$MATCH (n:Item) RETURN id(n){tail}$$) AS (v bigint)"),"42846",r#"cannot cast type graphid to bigint for column "v""#);
    }
    assert_age_error(
        &db,
        "SELECT * FROM cypher('typed', $$MATCH (n:Item) RETURN id(n)+0$$) AS (v agtype)",
        "42883",
        "operator does not exist: graphid + agtype",
    );
    assert_eq!(
        scalar(
            &db,
            "SELECT agtype_build_map('a',agtype_build_map('k',7),'n',NULL)"
        ),
        Value::Str(r#"{"a": {"k": 7}, "n": null}"#.into())
    );
    for key in [
        "ARRAY[1]",
        "ROW(1,2)",
        r#"'{"a":1}'::json"#,
        r#"'{"a":1}'::jsonb"#,
    ] {
        assert_age_error(
            &db,
            &format!("SELECT agtype_build_map({key},2)"),
            "22023",
            "key value must be scalar, not array, composite, or json",
        );
    }
    for (arguments, expected) in [
        (
            r"'k','\x41ff'::bytea,'\x41'::bytea,1",
            r#"{"k": "\\x41ff", "\\x41": 1}"#,
        ),
        (
            "'b',B'10101001','v',B'101'::varbit",
            r#"{"b": "10101001", "v": "101"}"#,
        ),
        (
            "'b',' z '::char(5),'d',1.500::numeric,'v',true",
            r#"{"b": " z   ", "d": 1.500::numeric, "v": true}"#,
        ),
        (
            "'j','[1.50,4,2.3e2,1e-03,10000.0]'::json",
            r#"{"j": [1.5, 4, 230.0, 0.001, 10000.0]}"#,
        ),
        (
            r#"'b','{"a":1}'::jsonb,'k',ARRAY[1,2]"#,
            r#"{"b": {"a": 1::numeric}, "k": [1, 2]}"#,
        ),
        (
            "'s',ARRAY[B'10',B'01'],'t',ARRAY['NaN'::numeric,1.5::numeric]",
            r#"{"s": ["10", "01"], "t": ["NaN", 1.5::numeric]}"#,
        ),
    ] {
        assert_eq!(
            scalar(&db, &format!("SELECT agtype_build_map({arguments})")),
            Value::Str(expected.into()),
            "{arguments}"
        );
    }
    assert_age_error(
        &db,
        "SELECT _graphid(0,1)",
        "22023",
        "label_id must be 1 .. 65535",
    );
    exec(&db,"CREATE FUNCTION public._graphid(int,bigint) RETURNS text LANGUAGE SQL IMMUTABLE AS $$SELECT 'outside'$$");
    exec(&db, "SET search_path=public,ag_catalog");
    assert_eq!(
        scalar(&db, "SELECT _graphid(1,2)"),
        Value::Str("outside".into())
    );
    assert_eq!(scalar(&db, &format!("SELECT {identity}")), created);
    exec(&db, "SET search_path=ag_catalog,public");
    assert_eq!(
        scalar(&db, "SELECT _graphid(_label_id('typed','Item'),1)"),
        created
    );
}

#[rstest::rstest]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn stored_age_calls_recover_their_catalog_identity(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("persistent.db");
    let db = crate::open_test_provider(provider, &path);
    exec(&db, "SET search_path=ag_catalog,public");
    exec(&db,"CREATE VIEW public.gr_ids AS SELECT _graphid(1,2) AS x, agtype_build_map('v',agtype_build_map()) AS m");
    drop(db);
    let db = crate::open_test_provider(provider, &path);
    exec(&db, "SET search_path=public");
    let definition = scalar(&db, "SELECT pg_get_viewdef('gr_ids'::regclass)");
    assert_eq!(definition,Value::Str(" SELECT ag_catalog._graphid(1, (2)::bigint) AS x,\n    ag_catalog.agtype_build_map('v', ag_catalog.agtype_build_map()) AS m;".into()));
    let expected = scalar(&db, "SELECT * FROM ag_catalog._graphid(1,2)");
    assert_eq!(scalar(&db, "SELECT x FROM gr_ids"), expected);
    assert_eq!(
        db.sql("SELECT _graphid(1,2)", &[]).unwrap_err().sqlstate(),
        Some("42883")
    );
    assert_eq!(
        scalar(&db, "SELECT m FROM gr_ids"),
        Value::Str(r#"{"v": {}}"#.into())
    );
}

#[rstest::rstest]
fn label_definition_precedes_entry_allocation(#[values(0, 1, 2, 3)] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &dir.path().join("labels.db"));
    exec(&db, "SET search_path=ag_catalog,public");
    exec(&db, "SELECT create_graph('ordered')");
    exec(
        &db,
        "SELECT * FROM cypher('ordered', $$CREATE (:Src)-[:LINK]->(:Dst)$$) AS(v agtype)",
    );
    assert_eq!(
        scalar(&db, "SELECT _label_id('ordered','LINK')"),
        Value::Int(4)
    );
    assert_eq!(
        scalar(&db, "SELECT _label_id('ordered','Dst')"),
        Value::Int(5)
    );
    exec(&db,"SELECT * FROM cypher('ordered', $$MATCH (n:Src) CREATE (m:Unused) RETURN id(m)$$) AS(v agtype) LIMIT 0");
    let sequence = |name: &str| {
        scalar(&db,&format!("SELECT last_value FROM pg_sequences WHERE schemaname='ordered' AND sequencename='{name}_id_seq'"))
    };
    assert_eq!(sequence("Unused"), Value::Null);
    assert_age_error(&db,"SELECT * FROM cypher('ordered', $$MATCH (n:Src) CREATE (m:Failed) RETURN id(n)$$) AS(v bigint)", "42846",r#"cannot cast type graphid to bigint for column "v""#);
    assert_eq!(sequence("_label"), Value::Int(7));
    assert_eq!(scalar(&db,"SELECT count(*) FROM pg_sequences WHERE schemaname='ordered' AND sequencename='Failed_id_seq'"),Value::Int(0));
    exec(&db,"SELECT * FROM cypher('ordered', $$MATCH (n:Src {k:1}) CREATE (m:Empty) RETURN id(m)$$) AS(v agtype)");
    assert_eq!(sequence("Empty"), Value::Null);
    assert_eq!(
        scalar(&db, "SELECT _label_id('ordered','Empty')"),
        Value::Int(8)
    );
}

#[rstest::rstest]
fn sql_and_cypher_limits_control_entry_reservations(#[values(0, 1, 2, 3)] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &dir.path().join("scan.db"));
    exec(&db, "SET search_path=ag_catalog,public");
    exec(&db, "SELECT create_graph('scan')");
    exec(
        &db,
        "SELECT * FROM cypher('scan', $$CREATE (:Source),(:Source),(:Source)$$) AS(v agtype)",
    );
    for (label, inner, outer, expected) in [
        ("OuterLimit", "", "LIMIT 1", 1),
        ("InnerLimit", "LIMIT 1", "", 1),
        ("Exhaust", "", "", 3),
        ("Sorted", "", "ORDER BY v LIMIT 1", 3),
        ("InnerSort", "ORDER BY id(m) LIMIT 1", "", 3),
        ("OffsetRows", "", "OFFSET 1 LIMIT 1", 2),
        ("Skipped", "SKIP 1 LIMIT 1", "", 2),
    ] {
        exec(&db,&format!("SELECT * FROM cypher('scan', $$MATCH (n:Source) CREATE (m:{label}) RETURN id(m) {inner}$$) AS(v agtype) {outer}"));
        assert_eq!(scalar(&db,&format!("SELECT last_value FROM pg_sequences WHERE schemaname='scan' AND sequencename='{label}_id_seq'")),Value::Int(expected),"{label}");
    }
}
