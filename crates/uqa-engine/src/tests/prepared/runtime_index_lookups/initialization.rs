//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Verify scalar lookup plans and the column identities used to simplify them.

use super::{Engine, Value};
use crate::tests::prepared::{explain_document, explain_text};

const SETUP: &str = "CREATE TABLE fact_access(id integer PRIMARY KEY, proof text NOT NULL, optional text, pending text) WITH (autovacuum_enabled=false);
    INSERT INTO fact_access VALUES (1,'x',NULL,NULL),(2,'y','ok','ok');
    ALTER TABLE fact_access ADD CONSTRAINT pending_nn NOT NULL pending NOT VALID";

fn rows(engine: &Engine, sql: &str, expected: &[i64]) {
    let result = engine
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    assert_eq!(result.rows.len(), expected.len(), "{sql}");
    for (row, &value) in expected.iter().enumerate() {
        assert_eq!(result.value_at(row, 0), Some(&Value::Int(value)), "{sql}");
    }
}

pub(super) fn check_plans(engine: &Engine, analyzed: bool) {
    let (kind, condition, width) = if analyzed {
        ("Seq Scan", "Filter", 4)
    } else {
        ("Index Scan", "Index Cond", 32)
    };
    for predicate in ["a.id = 'a77'", "a.id = 'a77' AND a.b_id IS NOT NULL"] {
        let query =
            format!("SELECT b.v FROM b WHERE b.id = (SELECT a.b_id FROM a WHERE {predicate})");
        for analyze in [false, true] {
            let sql = format!("EXPLAIN (VERBOSE, ANALYZE {analyze}, FORMAT JSON) {query}");
            let document = explain_document(engine, &sql);
            let plan = &document["Plan"];
            let inputs = plan["Plans"].as_array().unwrap();
            assert_eq!(inputs.len(), 1, "{sql}");
            let child = &inputs[0];
            assert_eq!(child["Parent Relationship"], "InitPlan");
            assert_eq!(child["Subplan Name"], "InitPlan 1");
            for node in [plan, child] {
                assert_eq!(
                    node.get("Actual Rows").and_then(serde_json::Value::as_u64),
                    analyze.then_some(1),
                    "{sql}"
                );
                assert_eq!(
                    node.get("Actual Loops").and_then(serde_json::Value::as_u64),
                    analyze.then_some(1),
                    "{sql}"
                );
                assert_eq!(node.get("Actual Total Time").is_some(), analyze, "{sql}");
                assert_eq!(
                    node.get("Rows Removed by Filter")
                        .and_then(serde_json::Value::as_u64),
                    (analyzed && analyze).then_some(255),
                    "{sql} {node}"
                );
            }
            for (node, table, target, expression) in [
                (plan, "b", "b.v", "(b.id = (InitPlan 1).col1)"),
                (child, "a", "a.b_id", "(a.id = 'a77'::text)"),
            ] {
                assert_eq!(node["Node Type"], kind, "{sql}");
                assert_eq!(node["Relation Name"], table);
                assert_eq!(node["Schema"], "public");
                assert_eq!(node["Alias"], table);
                assert_eq!(node["Plan Width"], width, "{sql} on {table}");
                assert_eq!(node["Output"], serde_json::json!([target]));
                assert_eq!(node[condition], expression);
                if analyzed {
                    assert!(node.get("Index Name").is_none());
                } else {
                    assert_eq!(node["Index Name"], format!("{table}_pkey"));
                    assert!(node.get("Filter").is_none());
                }
            }
        }
    }
}

#[test]
fn scalar_lookup_in_each_format_uses_its_own_alias_and_target() {
    let engine = Engine::new();
    engine.sql(SETUP, &[]).unwrap();
    let query="SELECT x.proof FROM fact_access AS x WHERE x.id=(SELECT y.id FROM fact_access AS y WHERE y.id=1 AND y.proof IS NOT NULL)";
    for (format, relationship, output) in [
        ("TEXT", "InitPlan 1\n", "Output: y.id"),
        ("JSON", "\"Parent Relationship\": \"InitPlan\"", "\"y.id\""),
        (
            "XML",
            "<Parent-Relationship>InitPlan</Parent-Relationship>",
            "<Item>y.id</Item>",
        ),
        ("YAML", "Parent Relationship: \"InitPlan\"", "- \"y.id\""),
    ] {
        let sql = format!("EXPLAIN (VERBOSE, COSTS ON, FORMAT {format}) {query}");
        let text = explain_text(&engine.sql(&sql, &[]).unwrap());
        for fragment in [
            "x.proof",
            "(x.id = (InitPlan 1).col1)",
            relationship,
            "Index Only Scan",
            output,
            "(y.id = 1)",
        ] {
            assert!(text.contains(fragment), "{format} lacks {fragment}");
        }
    }
}

#[test]
fn local_non_null_proofs_respect_aliases_composites_and_privileges() {
    let engine = Engine::new();
    engine.sql(SETUP, &[]).unwrap();
    for (sql,expected) in [
        ("SELECT id FROM fact_access WHERE id=1 AND proof IS NOT NULL",&[1][..]),
        ("SELECT id FROM fact_access WHERE id=1 AND optional IS NOT NULL",&[]),
        ("SELECT id FROM fact_access WHERE id=1 AND pending IS NOT NULL",&[]),
        ("SELECT x.id FROM public.fact_access AS x WHERE x.proof IS NOT NULL AND x.id=1",&[1]),
        ("SELECT x.id FROM fact_access AS x(id,optional,proof,pending) WHERE x.id=1 AND x.proof IS NOT NULL",&[]),
        ("WITH fact_access(id,proof) AS (VALUES (1,NULL::text)) SELECT id FROM fact_access WHERE id=1 AND proof IS NOT NULL",&[]),
        ("SELECT f.id FROM fact_access f LEFT JOIN fact_access g ON f.id=g.id AND g.id=2 WHERE f.id=1 AND g.proof IS NOT NULL",&[]),
        ("SELECT id FROM fact_access WHERE proof IS NOT NULL AND optional IS NOT NULL AND proof IS NOT NULL AND id=2",&[2]),
        ("SELECT id FROM fact_access WHERE id=1 OR proof IS NOT NULL ORDER BY id",&[1,2]),
        ("SELECT id FROM fact_access WHERE proof IS NOT NULL ORDER BY id",&[1,2]),
    ] {
        rows(&engine,sql,expected);
    }
    engine
        .sql(
            "CREATE TYPE fact_pair AS (k integer,v text);
         CREATE TABLE fact_rows(id integer PRIMARY KEY,v fact_pair NOT NULL);
         INSERT INTO fact_rows VALUES (1,ROW(1,NULL)::fact_pair),(2,ROW(2,'v')::fact_pair)",
            &[],
        )
        .unwrap();
    rows(
        &engine,
        "SELECT id FROM fact_rows WHERE v IS NOT NULL ORDER BY id",
        &[2],
    );

    engine.sql("CREATE ROLE fact_reader; GRANT SELECT (id) ON fact_access TO fact_reader; SET ROLE fact_reader",&[]).unwrap();
    let query = "SELECT id FROM fact_access WHERE proof IS NOT NULL AND id=1";
    assert_eq!(
        engine.sql(query, &[]).unwrap_err().sqlstate(),
        Some("42501")
    );
    rows(&engine, "SELECT id FROM fact_access WHERE id=1", &[1]);
    engine
        .sql(
            "RESET ROLE; GRANT SELECT (proof) ON fact_access TO fact_reader; SET ROLE fact_reader",
            &[],
        )
        .unwrap();
    rows(&engine, query, &[1]);
}

#[test]
fn catalog_predicates_keep_their_overloads_when_shadowing_search_operators() {
    let engine = Engine::new();
    engine.sql(SETUP, &[]).unwrap();
    engine.sql("CREATE SCHEMA app;
            CREATE FUNCTION app.text_match(text,text) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1=$2';
            CREATE FUNCTION app.text_match(integer,integer) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'SELECT $1<>$2';
            CREATE FUNCTION app.knn_match(integer,integer) RETURNS integer LANGUAGE sql IMMUTABLE AS 'SELECT $1+$2';
            SET search_path=app,public",&[]).unwrap();
    for prefix in ["app.", ""] {
        rows(
            &engine,
            &format!("SELECT id FROM fact_access WHERE {prefix}text_match(proof,'x')"),
            &[1],
        );
        rows(
            &engine,
            &format!("SELECT id FROM fact_access WHERE {prefix}text_match(id,1)"),
            &[2],
        );
        rows(
            &engine,
            &format!("SELECT id FROM fact_access WHERE NOT {prefix}text_match(id,2)"),
            &[2],
        );
        rows(&engine,&format!("SELECT knn_match(id,12) FROM fact_access WHERE id=(SELECT id FROM fact_access WHERE {prefix}text_match(id,1))"),&[14]);
    }
    for (query, state) in [
        (
            "SELECT id FROM fact_access WHERE text_match(missing,1)",
            "42703",
        ),
        ("SELECT id FROM fact_access WHERE knn_match(id,1)", "42804"),
    ] {
        assert_eq!(engine.sql(query, &[]).unwrap_err().sqlstate(), Some(state));
    }
}

#[test]
fn scalar_input_measurements_follow_slots_across_demand_and_empty_inputs() {
    let engine = Engine::new();
    engine.sql(SETUP, &[]).unwrap();
    for (filter,expected) in [
        ("id=(SELECT id FROM fact_access WHERE id=3)", &[(0,1)][..]),
        ("id=(SELECT NULL::integer)",&[(1,1)]),
        ("proof=(SELECT proof FROM fact_access WHERE id=3) AND id=(SELECT id FROM fact_access WHERE id=1)",&[(0,1),(1,1)]),
        ("id=(SELECT id FROM fact_access WHERE id=3) AND proof=(SELECT 'x'::text)",&[(0,1),(0,0)]),
    ] {
        let sql=format!("EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) SELECT proof FROM fact_access WHERE {filter}");
        let document=explain_document(&engine,&sql);
        let plans=document["Plan"]["Plans"].as_array().unwrap_or_else(||panic!("expected scalar inputs for {sql}"));
        assert_eq!(plans.len(),expected.len(),"{sql}");
        for (slot,(input,&(rows,loops))) in plans.iter().zip(expected).enumerate() {
            assert_eq!(input["Subplan Name"],format!("InitPlan {}",slot+1),"{sql}");
            assert_eq!(input["Actual Rows"],rows,"{sql}: {input}");
            assert_eq!(input["Actual Loops"],loops,"{sql}: {input}");
            assert!(input.get("Actual Total Time").is_none(),"{sql}");
            assert!(input.get("Total Cost").is_none(),"{sql}");
        }
    }
}

#[test]
fn unrelated_overloads_preserve_search_fields() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE searchrow(id int, body text);
        INSERT INTO searchrow VALUES (1,'needle'),(2,'other');
        CREATE INDEX searchrow_text ON searchrow USING gin(body);
        CREATE SCHEMA app; SET search_path=app,public",
            &[],
        )
        .unwrap();
    engine.sql("CREATE FUNCTION app.fts_match(integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS 'SELECT $1+1'",&[]).unwrap();
    rows(
        &engine,
        "SELECT id FROM searchrow WHERE body @@ 'needle'",
        &[1],
    );
    rows(
        &engine,
        "SELECT id FROM searchrow WHERE _all @@ 'needle'",
        &[1],
    );
    rows(
        &engine,
        "SELECT app.fts_match(id) FROM searchrow ORDER BY id",
        &[2, 3],
    );
    let builtin = "SELECT id FROM searchrow WHERE text_match(_all,'needle')";
    rows(&engine, builtin, &[1]);
    engine.sql("CREATE FUNCTION app.text_match(integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS 'SELECT $1 + 1'",&[]).unwrap();
    rows(&engine, builtin, &[1]);
    let error = engine
        .sql("SELECT app.text_match(body,'needle') FROM searchrow", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42883"), "{error}");
    for prefix in ["", "app."] {
        rows(
            &engine,
            &format!("SELECT {prefix}text_match(id) FROM searchrow ORDER BY id"),
            &[2, 3],
        );
    }
    engine.sql("CREATE FUNCTION app.text_match(integer, integer, integer DEFAULT 0) RETURNS integer LANGUAGE SQL IMMUTABLE AS 'SELECT $1+$2+$3'",&[]).unwrap();
    rows(&engine, builtin, &[1]);
    rows(
        &engine,
        "SELECT id FROM searchrow WHERE text_match(body,'needle')",
        &[1],
    );
    rows(
        &engine,
        "SELECT text_match(id,3) FROM searchrow ORDER BY id",
        &[4, 5],
    );
    engine
        .sql(
            "ALTER TABLE searchrow ADD COLUMN _all integer DEFAULT 2",
            &[],
        )
        .unwrap();
    rows(
        &engine,
        "SELECT text_match(_all,id) FROM searchrow ORDER BY id",
        &[3, 4],
    );
}

#[test]
fn scalar_key_residual_reduces_estimated_rows_without_a_second_scan_charge() {
    use uqa_sql::plan::UnifiedPlan;
    let engine = Engine::new();
    engine.sql("CREATE TABLE events(id bigint PRIMARY KEY, enabled boolean) WITH (autovacuum_enabled=false);
        INSERT INTO events SELECT i, i%2=1 FROM generate_series(1,1024) AS g(i);
        ANALYZE events",&[]).unwrap();
    let query = "SELECT id FROM events WHERE id = (SELECT 77::bigint)";
    let estimate = |sql: &str| {
        let plan = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0));
        crate::capabilities::statement_planning::estimate_engine_plan(&engine, &plan).unwrap()
    };
    let probe = estimate(query);
    for (test, count) in [("TRUE", 1), ("FALSE", 0)] {
        let sql = format!("{query} AND enabled = {test}");
        let filtered = estimate(&sql);
        assert!(
            filtered.rows > 0.0 && filtered.rows < probe.rows,
            "{probe:?} {filtered:?}"
        );
        assert!(filtered.execution > probe.execution);
        let doc = super::explain(&engine, &sql);
        assert_eq!(doc["Plan"]["Total Cost"], 8.30);
        assert_eq!(doc["Plan"]["Plan Rows"], 1.0);
        assert_eq!(doc["Plan"]["Actual Rows"], count);
        assert_eq!(doc["Plan"]["Rows Removed by Filter"], 1 - count);
    }
}
