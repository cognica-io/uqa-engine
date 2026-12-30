//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Values captured from `PostgreSQL` 18.4 with Apache AGE 1.8.0.
use super::{exec, scalar, Engine, Value};

#[test]
fn operator_class_totals_include_installed_age_families() {
    let result = exec(
        &Engine::new(),
        "SELECT count(*) AS classes,count(*) FILTER(WHERE opcmethod=403) AS btree FROM pg_opclass",
    );
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.rows[0]["classes"], Value::Int(182));
    assert_eq!(result.rows[0]["btree"], Value::Int(46));
}

#[test]
fn index_support_uses_declared_overloads_and_hashes_structured_values() {
    let engine = Engine::new();
    exec(&engine, "SET search_path = ag_catalog, pg_catalog");
    for (call, expected) in [
        ("graphid_btree_cmp('123'::graphid,'234'::graphid)", -1),
        ("graphid_hash_cmp('281474976710657'::graphid)", 65537),
        ("graphid_hash_cmp(NULL)", 0),
        ("gin_compare_agtype('a','z')", -25),
        ("gin_compare_agtype('abc','abcdef')", -1),
        ("agtype_btree_cmp('1'::agtype,'3'::agtype)", -1),
        (r#"agtype_btree_cmp('"a"'::agtype,'"z"'::agtype)"#, -1),
        ("agtype_btree_cmp('[]'::agtype,'{}'::agtype)", 1),
        ("agtype_btree_cmp(null,'null'::agtype)", 1),
        ("agtype_btree_cmp(null,null)", 0),
    ] {
        assert_eq!(
            scalar(&engine, &format!("SELECT {call}")),
            Value::Int(expected),
            "{call}"
        );
    }
    assert_eq!(
        scalar(&engine, "SELECT graphid_btree_cmp(NULL,NULL)"),
        Value::Null
    );
}

#[test]
fn index_hashes_match_age_for_nested_values_and_entity_ids() {
    let engine = Engine::new();
    exec(&engine, "SET search_path = ag_catalog, pg_catalog");
    for (value, expected) in [
        ("'null'", -505_290_271),
        ("'1'", -123_017_199),
        ("'3'", 4_654_134),
        ("'true'", -123_017_199),
        ("'false'", -447_686_444),
        ("'3.5'", -298_033_416),
        ("'1.25::numeric'", -1_263_085_836),
        (r#"'"hi"'"#, -501_477_214),
        ("'[]'", 0),
        ("'{}'", 0),
        ("'[1, 2]'", 1_566_914_700),
        (r#"'{"aaa":1, "b":2}'"#, 199_039_886),
        (r#"'[[], 3, {"a": [3, "Hi"]}]'"#, -1_393_668_250),
        (
            r#"'{"id": 281474976710657, "label": "Thing", "properties": {}}::vertex'"#,
            992_093_222,
        ),
        ("NULL", 0),
    ] {
        assert_eq!(
            scalar(
                &engine,
                &format!("SELECT ag_catalog.agtype_hash_cmp({value}::agtype)")
            ),
            Value::Int(expected),
            "{value}"
        );
    }
}

#[test]
fn declared_index_classes_preserve_graph_key_identity() {
    let engine = Engine::new();
    exec(&engine, "SET search_path = ag_catalog, public");
    exec(&engine, "CREATE TABLE graph_keys (g graphid, n agtype)");
    exec(
        &engine,
        "INSERT INTO graph_keys VALUES ('1', '11'), ('2', '2')",
    );
    exec(
        &engine,
        "CREATE UNIQUE INDEX graph_unique ON graph_keys (g ag_catalog.graphid_ops)",
    );
    exec(
        &engine,
        "CREATE UNIQUE INDEX value_unique ON graph_keys (n)",
    );
    assert_eq!(
        scalar(
            &engine,
            "SELECT g = '2'::graphid FROM graph_keys ORDER BY n LIMIT 1"
        ),
        Value::Bool(true)
    );
    assert_eq!(
        engine
            .sql("INSERT INTO graph_keys VALUES ('3', '2.0')", &[])
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
    assert_eq!(
        engine
            .sql("INSERT INTO graph_keys VALUES ('1', '0')", &[])
            .unwrap_err()
            .sqlstate(),
        Some("23505")
    );
}

#[test]
fn index_support_accepts_retained_graph_values() {
    let db = Engine::new();
    exec(&db, "SET search_path=ag_catalog,public,pg_catalog;
               CREATE TYPE public.payload AS (v agtype, g graphid);
               CREATE TABLE public.container (p public.payload);
               INSERT INTO public.container VALUES (ROW('1'::agtype,'281474976710657'::graphid)::public.payload)");
    for (expression, expected) in [
        ("agtype_hash_cmp((p).v)", -123_017_199),
        ("graphid_hash_cmp((p).g)", 65537),
        ("agtype_btree_cmp((p).v,'2'::agtype)", -1),
        ("graphid_btree_cmp('281474976710657'::graphid,(p).g)", 0),
    ] {
        assert_eq!(
            scalar(&db, &format!("SELECT {expression} FROM public.container")),
            Value::Int(expected)
        );
    }
    let operators = exec(
        &db,
        "SELECT o.oprname FROM pg_amop a JOIN pg_opfamily f ON a.amopfamily=f.oid
        JOIN pg_operator o ON o.oid=a.amopopr WHERE f.opfnamespace='ag_catalog'::regnamespace
        AND f.opfname='agtype_ops_btree' AND a.amopstrategy IN (4,5) ORDER BY a.amopstrategy",
    );
    assert_eq!(operators.rows[0]["oprname"], Value::Str(">".into()));
    assert_eq!(operators.rows[1]["oprname"], Value::Str(">=".into()));
}

#[test]
fn every_age_array_depends_internally_on_its_element() {
    let db = Engine::new();
    let rows = exec(
        &db,
        "SELECT t.typname, d.deptype FROM pg_type t
        LEFT JOIN pg_depend d ON d.classid='pg_type'::regclass AND d.objid=t.typarray
            AND d.refclassid='pg_type'::regclass AND d.refobjid=t.oid
        WHERE t.typnamespace='ag_catalog'::regnamespace AND t.typarray<>0 ORDER BY t.typname",
    );
    let names = rows
        .rows
        .iter()
        .map(|row| {
            assert_eq!(row["deptype"], Value::Str("i".into()), "{row:?}");
            let Value::Str(name) = &row["typname"] else {
                panic!("{row:?}")
            };
            name.as_str()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "ag_graph",
            "ag_label",
            "agtype",
            "edge",
            "graphid",
            "label_id",
            "label_kind",
            "vertex"
        ]
    );
}
