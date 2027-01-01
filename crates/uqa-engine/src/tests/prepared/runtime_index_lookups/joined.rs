//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The child relationships, estimates and execution counts below follow
//! `PostgreSQL` 18.4 with the same analyzed and unsampled input heaps.

use super::{Engine, Value, CHAIN, JOIN, JSON, MEMBERSHIP};
use crate::tests::prepared::{explain_document, explain_text};

const LEFT: &str = "SELECT a.id,b.v FROM a LEFT JOIN b ON a.b_id=b.id WHERE a.id='a77'";
const ALIASED: &str =
    "SELECT z.v FROM public.b AS z WHERE z.id IN (SELECT x.b_id FROM public.a AS x WHERE x.id='a77')";

fn observed(node: &JSON, count: Option<(u64, u64)>, timing: bool) {
    assert_eq!(
        node.get("Actual Rows").and_then(JSON::as_u64),
        count.map(|n| n.0),
        "{node}"
    );
    assert_eq!(
        node.get("Actual Loops").and_then(JSON::as_u64),
        count.map(|n| n.1),
        "{node}"
    );
    for field in ["Actual Startup Time", "Actual Total Time"] {
        assert_eq!(
            node.get(field).is_some(),
            timing && count.is_some(),
            "{node}"
        );
    }
}

pub(super) fn check_plans(db: &Engine, sampled: bool) {
    for (query, left, input, target) in [
        (JOIN, false, "a", "b"),
        (LEFT, true, "a", "b"),
        (MEMBERSHIP, false, "a", "b"),
        (ALIASED, false, "x", "z"),
    ] {
        for execute in [false, true] {
            let sql = format!("EXPLAIN (VERBOSE, ANALYZE {execute}, FORMAT JSON) {query}");
            let doc = explain_document(db, &sql);
            let plan = &doc["Plan"];
            let probe = &plan["Plans"][0];
            let inner = &plan["Plans"][1];
            let width = if sampled { 4 } else { 32 };
            assert_eq!(
                plan["Node Type"],
                if sampled { "Hash Join" } else { "Nested Loop" },
                "{sql}"
            );
            let kind = match (left, sampled) {
                (true, true) => "Right",
                (true, false) => "Left",
                _ => "Inner",
            };
            assert_eq!(plan["Join Type"], kind, "{sql}");
            assert_eq!(plan["Inner Unique"], true, "{sql}");
            assert_eq!(
                plan["Plan Width"],
                if left { 2 * width } else { width },
                "{sql}"
            );
            assert_eq!(probe["Parent Relationship"], "Outer", "{sql}");
            assert_eq!(inner["Parent Relationship"], "Inner", "{sql}");
            observed(plan, execute.then_some((1, 1)), true);
            observed(inner, execute.then_some((1, 1)), true);
            observed(
                probe,
                execute.then_some((if sampled { 256 } else { 1 }, 1)),
                true,
            );
            let equality = format!("({target}.id = {input}.b_id)");
            let predicate = format!("({input}.id = 'a77'::text)");
            let (selected, other) = if sampled {
                let hashed = &inner["Plans"][0];
                assert_eq!(plan["Hash Cond"], equality, "{sql}");
                assert_eq!(inner["Node Type"], "Hash");
                assert_eq!(inner["Output"], hashed["Output"]);
                assert_eq!(inner["Startup Cost"], hashed["Total Cost"]);
                assert_eq!(hashed["Parent Relationship"], "Outer");
                assert_eq!(hashed["Filter"], predicate);
                assert_eq!(hashed["Node Type"], "Seq Scan");
                assert_eq!(probe["Node Type"], "Seq Scan");
                observed(hashed, execute.then_some((1, 1)), true);
                assert_eq!(
                    hashed.get("Rows Removed by Filter").and_then(JSON::as_u64),
                    execute.then_some(255),
                    "{sql}"
                );
                assert!(probe.get("Rows Removed by Filter").is_none());
                assert!(inner.get("Rows Removed by Filter").is_none());
                (hashed, probe)
            } else {
                assert_eq!(inner["Index Name"], "b_pkey", "{sql}");
                assert_eq!(inner["Index Cond"], equality);
                assert_eq!(probe["Index Name"], "a_pkey");
                assert_eq!(probe["Index Cond"], predicate);
                (probe, inner)
            };
            assert_eq!(selected["Alias"], input);
            assert_eq!(other["Alias"], target);
            assert_eq!(
                selected["Plan Width"],
                if left { 2 * width } else { width },
                "{sql}"
            );
            assert_eq!(other["Plan Width"], 2 * width);
        }
    }

    let doc = explain_document(
        db,
        &format!("EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, FORMAT JSON) {CHAIN}"),
    );
    let root = &doc["Plan"];
    let pair = &root["Plans"][0];
    assert_eq!(root["Node Type"], "Nested Loop");
    assert_eq!(
        pair["Node Type"],
        if sampled { "Hash Join" } else { "Nested Loop" }
    );
    assert_eq!(pair["Output"], serde_json::json!(["a.b_id"]));
    assert_eq!(root["Plans"][1]["Index Cond"], "(b.id = a.b_id)");
    for node in [pair, &root["Plans"][1]] {
        observed(node, Some((1, 1)), false);
    }
}

#[test]
fn joins_keep_the_same_inputs_in_all_formats_and_skip_unneeded_children() {
    let db = Engine::new();
    super::seed(&db);
    for sampled in [false, true] {
        if sampled {
            db.sql("ANALYZE a; ANALYZE b", &[]).unwrap();
        }
        for (format, role) in [
            ("TEXT", "->  "),
            ("JSON", "\"Parent Relationship\": \"Inner\""),
            ("XML", "<Parent-Relationship>Inner</Parent-Relationship>"),
            ("YAML", "Parent Relationship: \"Inner\""),
        ] {
            let query = format!("EXPLAIN (VERBOSE, COSTS OFF, FORMAT {format}) {ALIASED}");
            let result = explain_text(&db.sql(&query, &[]).unwrap());
            for part in [
                role,
                "z.v",
                "(z.id = x.b_id)",
                "(x.id = 'a77'::text)",
                if sampled { "Hash Join" } else { "Nested Loop" },
            ] {
                assert!(result.contains(part), "{format} lacks {part}");
            }
        }
        for (query, outer) in [(JOIN, false), (LEFT, true), (MEMBERSHIP, false)] {
            let missing = query.replace("'a77'", "'missing'");
            let sql = format!("EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) {missing}");
            let doc = explain_document(&db, &sql);
            let root = &doc["Plan"];
            observed(root, Some((0, 1)), false);
            assert_eq!(root["Inner Unique"], true, "{sql}");
            let probe = &root["Plans"][0];
            let build = &root["Plans"][1];
            for node in [root, probe, build] {
                assert!(node.get("Total Cost").is_none() && node.get("Output").is_none());
            }
            if sampled {
                let scan = &build["Plans"][0];
                observed(scan, Some((0, 1)), false);
                observed(build, Some((0, 1)), false);
                observed(probe, Some(if outer { (0, 0) } else { (1, 1) }), false);
                assert_eq!(scan["Filter"], "(id = 'missing'::text)");
            } else {
                observed(probe, Some((0, 1)), false);
                observed(build, Some((0, 0)), false);
                assert_eq!(probe["Index Cond"], "(id = 'missing'::text)");
                assert_eq!(build["Index Cond"], "(id = a.b_id)");
            }
        }
    }
    db.sql("DELETE FROM b WHERE id='b77'", &[]).unwrap();
    let result = db.sql(LEFT, &[]).unwrap();
    assert_eq!(result.rows.len(), 1);
    assert_eq!(result.value_at(0, 0), Some(&Value::Str("a77".into())));
    assert_eq!(result.value_at(0, 1), Some(&Value::Null));
}

#[test]
fn a_sequential_inner_scan_stops_only_on_a_proven_unique_match() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE links(id text PRIMARY KEY, ref text) WITH (autovacuum_enabled=false);
         CREATE TABLE items(id text PRIMARY KEY, payload text) WITH (autovacuum_enabled=false);
         INSERT INTO links VALUES ('stable','a'),('moved','b'),('lost','c'),('empty',NULL);
         INSERT INTO items VALUES ('a','one'),('b','two'),('c','three');
         ANALYZE links; ANALYZE items",
        &[],
    )
    .unwrap();
    for (kind, preserve_left) in [("JOIN", false), ("LEFT JOIN", true)] {
        for (condition, left_first) in [("l.ref=i.id", true), ("i.id=l.ref", false)] {
            for (name, reads, matched) in [
                ("stable", 1, true),
                ("moved", 2, true),
                ("empty", 3, false),
                ("absent", 0, false),
            ] {
                let sql=format!("EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, FORMAT JSON) SELECT i.payload FROM links l {kind} items i ON {condition} WHERE l.id='{name}'");
                let doc = explain_document(&db, &sql);
                let root = &doc["Plan"];
                assert_eq!(root["Node Type"], "Nested Loop", "{sql}: {root}");
                assert_eq!(root["Total Cost"], 2.12, "{sql}: {root}");
                assert_eq!(root["Inner Unique"], true);
                assert_eq!(
                    root["Join Filter"],
                    if preserve_left && left_first {
                        "(l.ref = i.id)"
                    } else {
                        "(i.id = l.ref)"
                    }
                );
                assert!(root.get("Hash Cond").is_none());
                let left = reads != 0;
                observed(
                    root,
                    Some((u64::from(matched || (left && preserve_left)), 1)),
                    false,
                );
                observed(&root["Plans"][0], Some((u64::from(left), 1)), false);
                assert_eq!(
                    root["Plans"][0]["Rows Removed by Filter"],
                    4 - u64::from(left)
                );
                let inner = &root["Plans"][1];
                assert_eq!(inner["Node Type"], "Seq Scan");
                observed(inner, Some((reads, u64::from(left))), false);
            }
        }
    }
    db.sql("ALTER TABLE items DROP CONSTRAINT items_pkey; INSERT INTO items VALUES ('b','other'); ANALYZE items",&[]).unwrap();
    for kind in ["JOIN", "LEFT JOIN"] {
        let sql = format!(
            "SELECT i.payload FROM links l {kind} items i ON l.ref=i.id WHERE l.id='moved'"
        );
        let doc = explain_document(
            &db,
            &format!("EXPLAIN (ANALYZE, VERBOSE, TIMING OFF, FORMAT JSON) {sql}"),
        );
        let root = &doc["Plan"];
        assert_eq!(root["Node Type"], "Nested Loop", "{root}");
        assert_eq!(root["Inner Unique"], false);
        assert_eq!(root["Total Cost"], 2.14);
        observed(root, Some((2, 1)), false);
        observed(&root["Plans"][1], Some((4, 1)), false);
        let rows = db.sql(&sql, &[]).unwrap();
        assert_eq!(rows.rows.len(), 2);
        for value in ["two", "other"] {
            assert!((0..2).any(|index| rows.value_at(index, 0) == Some(&Value::Str(value.into()))));
        }
    }
}

#[test]
fn scan_filters_keep_distinct_counts_for_each_input_in_every_format() {
    let db = Engine::new();
    super::seed(&db);
    db.sql("ANALYZE a; ANALYZE b", &[]).unwrap();
    for (format, field) in [
        ("TEXT", "Rows Removed by Filter: 255"),
        ("JSON", "\"Rows Removed by Filter\": 255"),
        (
            "XML",
            "<Rows-Removed-by-Filter>255</Rows-Removed-by-Filter>",
        ),
        ("YAML", "Rows Removed by Filter: 255"),
    ] {
        for (query, count) in [(super::SCALAR, 2), (JOIN, 1)] {
            for analyze in [false, true] {
                let sql =
                    format!("EXPLAIN (ANALYZE {analyze}, COSTS OFF, FORMAT {format}) {query}");
                let result = explain_text(&db.sql(&sql, &[]).unwrap());
                assert_eq!(
                    result
                        .lines()
                        .filter(|line| line.trim_start().starts_with(field))
                        .count(),
                    if analyze { count } else { 0 },
                    "{sql}: {result}"
                );
            }
        }
    }
    let plan = explain_document(
        &db,
        "EXPLAIN (ANALYZE, FORMAT JSON) SELECT v FROM b WHERE v <> 'absent'",
    );
    assert_eq!(plan["Plan"]["Rows Removed by Filter"], 0, "{plan}");
    let limited = explain_document(
        &db,
        "EXPLAIN (ANALYZE, FORMAT JSON) SELECT v FROM b WHERE v = 'absent' LIMIT 1",
    );
    let limit = &limited["Plan"];
    assert_eq!(limit["Node Type"], "Limit");
    assert!(limit.get("Rows Removed by Filter").is_none());
    assert_eq!(limit["Plans"][0]["Rows Removed by Filter"], 256, "{limit}");
}

#[test]
fn computed_equalities_and_lossy_comparisons_do_not_prove_singletons() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE driver(id int PRIMARY KEY, k int NOT NULL) WITH (autovacuum_enabled=false);
         INSERT INTO driver VALUES (1,7),(2,4),(3,7);
         CREATE TABLE rights(id int PRIMARY KEY, k int, other int) WITH (autovacuum_enabled=false);
         INSERT INTO rights VALUES (1,7,0),(2,7,1);
         CREATE TABLE bigkeys(id bigint PRIMARY KEY,k int NOT NULL) WITH (autovacuum_enabled=false);
         INSERT INTO bigkeys VALUES (9007199254740992,1),(9007199254740993,1)",
        &[],
    )
    .unwrap();
    for term in ["r.id=r.other+1", "r.other+1=r.id"] {
        let sql = format!("SELECT l.k,r.id FROM driver l JOIN rights r ON l.k=r.k WHERE {term}");
        let doc = super::explain(&db, &sql);
        let plan = &doc["Plan"];
        assert_eq!(plan["Inner Unique"], false, "{plan}");
        assert_eq!(plan["Actual Rows"], 4, "{plan}");
        assert_eq!(db.sql(&sql, &[]).unwrap().rows.len(), 4);
    }
    for term in [
        "t.id=9007199254740992::float8",
        "9007199254740992::float8=t.id",
    ] {
        let input = format!("SELECT t.k FROM bigkeys t WHERE {term}");
        assert_eq!(db.sql(&input, &[]).unwrap().rows.len(), 2);
        let sql = format!("SELECT d.id FROM driver d WHERE d.id IN ({input})");
        let rows = db.sql(&sql, &[]).unwrap();
        assert_eq!(rows.rows.len(), 1, "{sql}");
        assert_eq!(rows.value_at(0, 0), Some(&Value::Int(1)));
    }
}

#[test]
fn mixed_temporal_operands_do_not_advertise_a_hash_table() {
    let db = Engine::new();
    db.sql(
        "CREATE TABLE dates(d date); CREATE TABLE instants(d timestamptz);
            INSERT INTO dates VALUES('2016-02-01'); INSERT INTO instants VALUES('2016-02-01')",
        &[],
    )
    .unwrap();
    for on in ["t.d=i.d", "i.d=t.d"] {
        let query = format!("SELECT t.d FROM dates t JOIN instants i ON {on}");
        for analyze in [true, false] {
            let sql = format!("EXPLAIN (ANALYZE {analyze}, FORMAT JSON) {query}");
            let doc = explain_document(&db, &sql);
            let plan = &doc["Plan"];
            assert_eq!(plan["Node Type"], "Nested Loop", "{plan}");
            assert!(plan.get("Hash Cond").is_none());
            if analyze {
                assert_eq!(plan["Actual Rows"], 1);
                assert!(doc["Node Executions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|node| node["Node Type"] != "Hash"));
            }
        }
    }
}
