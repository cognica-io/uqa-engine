//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Values captured from `PostgreSQL` 18.4 with Apache AGE 1.8.0.
use super::{exec, scalar, Engine, Value};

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
