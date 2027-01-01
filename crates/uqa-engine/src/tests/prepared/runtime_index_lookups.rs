//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

mod conjuncts;
mod initialization;
mod joined;

use crate::{tests::providers::Provider, Engine};
use serde_json::Value as JSON;
use uqa_core::Value;

const SCALAR: &str = "SELECT b.v FROM b WHERE b.id = (SELECT a.b_id FROM a WHERE a.id = 'a77')";
const MEMBERSHIP: &str =
    "SELECT b.v FROM b WHERE b.id IN (SELECT a.b_id FROM a WHERE a.id = 'a77')";
const JOIN: &str = "SELECT b.v FROM a JOIN b ON b.id = a.b_id WHERE a.id = 'a77'";
const CHAIN: &str =
    "SELECT b.v FROM s JOIN a ON a.id = s.a_id JOIN b ON b.id = a.b_id WHERE s.id = 's77'";

fn explain(engine: &Engine, query: &str) -> JSON {
    super::explain_document(
        engine,
        &format!("EXPLAIN (ANALYZE, TIMING FALSE, FORMAT JSON) {query}"),
    )
}

fn check_lookup_before_analyze(engine: &Engine) {
    let doc = explain(
        engine,
        "SELECT b.v FROM b WHERE b.id = (SELECT 'b77'::text)",
    );
    let relations = doc["Node Estimates"].as_array().unwrap();
    let target = relations
        .iter()
        .find(|node| node["Relation Name"] == "b")
        .unwrap();
    assert_eq!(target["Plan Rows"].as_f64(), Some(1.0), "{doc}");
    assert!(target["Total Cost"].as_f64().unwrap() < 64.0, "{doc}");
    let nodes = doc["Node Executions"].as_array().unwrap();
    for kind in ["Relation Scan", "Index Scan"] {
        let scans: Vec<_> = nodes
            .iter()
            .filter(|node| node["Node Type"] == kind)
            .collect();
        assert_eq!(scans.len(), 1, "{doc}");
        assert_eq!(scans[0]["Actual Rows"].as_f64(), Some(1.0), "{doc}");
        assert_eq!(scans[0]["Actual Loops"].as_f64(), Some(1.0), "{doc}");
    }
}

fn check_join_probe_costs(engine: &Engine) {
    let direct = explain(engine, "SELECT v FROM b WHERE id='b77'");
    let joined = explain(
        engine,
        "SELECT r.v FROM public.a AS l JOIN public.b AS r ON l.b_id=r.id WHERE l.id='a77'",
    );
    let relation = |doc: &JSON, name: &str| {
        let node = doc["Node Estimates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["Relation Name"] == name)
            .unwrap_or_else(|| panic!("missing {name}: {doc}"));
        ["Startup Cost", "Total Cost", "Plan Rows"].map(|key| node[key].as_f64().unwrap())
    };
    let probe = relation(&joined, "public.b");
    assert_eq!(probe, relation(&direct, "b"));
    let outer = relation(&joined, "public.a");
    assert_eq!(probe[2], 1.0);
    assert_eq!(outer[2], 1.0);
    assert!(probe[0] < probe[1]);
}

fn check_access(document: &JSON, indexed: bool, costs: [f64; 2]) {
    let executed = document["Node Executions"].as_array().unwrap();
    let mut probes = executed
        .iter()
        .filter(|node| node["Node Type"] == "Index Scan");
    if indexed {
        let probe = probes
            .next()
            .unwrap_or_else(|| panic!("no index scan: {executed:?}"));
        assert_eq!(probe["Actual Rows"], 1, "{executed:?}");
        assert_eq!(probe["Actual Loops"], 1, "{executed:?}");
    }
    assert!(probes.next().is_none(), "{executed:?}");
    let plan = &document["Plan"];
    assert_eq!(plan["Startup Cost"].as_f64(), Some(costs[0]), "{plan}");
    assert_eq!(plan["Total Cost"].as_f64(), Some(costs[1]), "{plan}");
}

fn seed(engine: &Engine) {
    // Compare the same snapshots before and after explicit ANALYZE.
    // In memory, planning can collect statistics without a background worker.
    engine
        .sql(
            "CREATE TABLE a (id text PRIMARY KEY, b_id text NOT NULL) WITH (autovacuum_enabled=false);
        CREATE TABLE b (v text NOT NULL, id text PRIMARY KEY) WITH (autovacuum_enabled=false);
        CREATE TABLE s (id text PRIMARY KEY, a_id text NOT NULL) WITH (autovacuum_enabled=false);
        INSERT INTO a SELECT 'a' || i, 'b' || i FROM generate_series(1,256) AS g(i);
        INSERT INTO b (id,v) SELECT 'b' || i, 'v' || i FROM generate_series(1,256) AS g(i);
        INSERT INTO s SELECT 's' || i, 'a' || i FROM generate_series(1,256) AS g(i)",
            &[],
        )
        .unwrap();
}

fn check_selective_plans(engine: &Engine, analyzed: bool) {
    initialization::check_plans(engine, analyzed);
    joined::check_plans(engine, analyzed);
    // PostgreSQL 18.4 prices each residual comparison on all 256 rows of a
    // sequential path, and only on matching rows of a unique probe.
    let single = [[8.32, 16.34], [5.20, 10.40]];
    let residual = [[8.32, 16.34], [5.20, 11.04]];
    let two_inputs = [[8.33, 16.35], [5.21, 11.05]];
    for (query, relation_count, join_count, scalar) in [
        (SCALAR, 2, 0, Some(single)),
        (MEMBERSHIP, 2, 1, None),
        (JOIN, 2, 1, None),
        (CHAIN, 3, 2, None),
        ("EXECUTE lookup_chain('s77')", 3, 2, None),
        (
            "SELECT v FROM b WHERE id=(SELECT b_id FROM a WHERE id='a77')",
            2,0,Some(single),
        ),
        (
            "SELECT v FROM b WHERE id=(SELECT b_id FROM a WHERE id='a77') AND v <> 'absent'",
            2,0,Some(residual),
        ),
        (
            "SELECT v FROM b WHERE v=(SELECT 'v77'::text) AND id=(SELECT b_id FROM a WHERE id='a77')",
            2,0,Some(two_inputs),
        ),
        (
            "SELECT v FROM b WHERE id=(SELECT b_id FROM a WHERE id='a77') AND v=(SELECT 'v77'::text)",
            2,0,Some(two_inputs),
        ),
        (
            "SELECT v FROM b WHERE id IN (SELECT b_id FROM a WHERE id='a77') AND v=(SELECT 'v77'::text)",
            2,0,None,
        ),
    ] {
        let result = engine.sql(query, &[]).unwrap();
        assert_eq!(result.rows.len(), 1, "{query}");
        assert_eq!(
            result.value_at(0, 0),
            Some(&Value::Str("v77".into())),
            "{query}"
        );
        let document = explain(engine, query);
        let relations = document["Node Estimates"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| node["Node Type"] == "Relation")
            .collect::<Vec<_>>();
        assert_eq!(relations.len(), relation_count, "{query}: {relations:?}");
        // With measured two-page inputs PostgreSQL hashes the filtered relation
        // and reads its peer once. A third table can still use a parameterized
        // index scan on the hash result.
        let scanned = match (analyzed, join_count) {
            (true, 1) => Some("b"),
            (true, 2) => Some("a"),
            _ => None,
        };
        for node in relations {
            let rows = node["Plan Rows"].as_f64().unwrap();
            let cost = node["Total Cost"].as_f64().unwrap();
            if scanned.is_some_and(|name| node["Relation Name"] == name) {
                assert_eq!(rows, 256.0, "{query}: {node}");
                assert_eq!(node["Total Cost"], 4.56, "{query}: {node}");
            } else {
                assert!(rows <= 1.0 && cost < 64.0, "{query}: {node}");
            }
        }
        if analyzed && join_count == 1 {
            let plan = &document["Plan"];
            assert_eq!(plan["Startup Cost"], 5.21, "{query}: {plan}");
            assert_eq!(plan["Total Cost"], 10.46, "{query}: {plan}");
        } else if analyzed && join_count == 2 {
            let plan = &document["Plan"];
            assert_eq!(plan["Startup Cost"], 5.36, "{query}: {plan}");
            assert_eq!(plan["Total Cost"], 10.68, "{query}: {plan}");
        }
        let executed = document["Node Executions"].as_array().unwrap();
        if let Some(costs) = scalar {
            check_access(&document, !analyzed, costs[usize::from(analyzed)]);
        } else if join_count == 0 {
            assert!(
                executed
                    .iter()
                    .any(|op| op["Node Type"] == "Index Scan"
                        && op["Actual Rows"].as_f64() == Some(1.0)),
                "{query}: {executed:?}"
            );
        }
        let scans: Vec<_> = executed
            .iter()
            .filter(|op| op["Node Type"] == "Relation Scan")
            .collect();
        assert_eq!(scans.len(), relation_count, "{query}: {scans:?}");
        let mut rows = Vec::new();
        for scan in scans {
            rows.push(scan["Actual Rows"].as_u64().unwrap());
            assert_eq!(scan["Actual Loops"], 1, "{query}: {scan}");
        }
        rows.sort_unstable();
        let mut expected = vec![1; relation_count];
        if scanned.is_some() {
            expected[relation_count - 1] = 256;
        }
        assert_eq!(rows, expected, "{query}: {executed:?}");
    }
}

#[test]
fn analyzed_subquery_keys_share_the_indexed_columns_equality_domain() {
    use uqa_planner::statement_planning::PlannerStatisticsCatalog;
    use uqa_sql::catalog::index::lookup::{EqualityDomain, SubqueryKeys};
    use uqa_sql::plan::{ExecutablePlanOptimizer, RelationalPlan, UnifiedPlan};

    let engine = Engine::new();
    engine.sql("CREATE TABLE a(id text PRIMARY KEY, b_id text); CREATE TABLE b(id text PRIMARY KEY, v text)", &[]).unwrap();
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    // A non-unique filter must retain the set and its original equality domain.
    for sql in [
        SCALAR,
        "SELECT b.v FROM b WHERE b.id IN (SELECT a.b_id FROM a WHERE a.b_id='b77')",
    ] {
        let input = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0));
        let executable = engine.plan_for_execution(input, &[]).unwrap();
        let UnifiedPlan::Query(query) = executable.as_ref() else {
            panic!("expected query")
        };
        let RelationalPlan::QueryBlock(block) = &query.root else {
            panic!("expected query block")
        };
        let filter = block.r#where.as_ref().unwrap();
        let (field, key) =
            SubqueryKeys::predicate(filter).unwrap_or_else(|| panic!("{sql}: {filter:?}"));
        let column = engine
            .lookup_column("b", field)
            .unwrap()
            .expect("indexed base column");
        assert!(column.unique);
        assert_eq!(column.domain, EqualityDomain::Text);
        let inner = &block.subqueries[key.slot()];
        assert_eq!(
            engine.subquery_key_domain(inner, &control).unwrap(),
            Some(column.domain),
            "{sql}: {inner:?}"
        );
        assert!(
            engine
                .placed_filters(block, block.from.as_ref().unwrap(), &control)
                .unwrap()
                .is_some(),
            "{sql}: {filter:?}"
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn selective_runtime_keys_bound_relation_access(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("runtime-keys.db"));
    seed(&engine);
    engine.sql(
        "SET plan_cache_mode=force_generic_plan;
         PREPARE lookup_chain(text) AS SELECT b.v FROM s JOIN a ON a.id=s.a_id JOIN b ON b.id=a.b_id WHERE s.id=$1",
        &[],
    ).unwrap();
    check_lookup_before_analyze(&engine);
    check_join_probe_costs(&engine);
    check_selective_plans(&engine, false);
    engine.sql("ANALYZE a; ANALYZE b; ANALYZE s", &[]).unwrap();
    check_selective_plans(&engine, true);
    engine
        .sql(
            "CREATE TABLE int_target(k bigint PRIMARY KEY) WITH (autovacuum_enabled=false);
         INSERT INTO int_target SELECT i FROM generate_series(-1,254) AS g(i)",
            &[],
        )
        .unwrap();
    let check_integer = |indexed, costs| {
        for value in [-1, 77] {
            let sql = format!("SELECT k FROM int_target WHERE k=(SELECT {value}::bigint)");
            assert_eq!(
                engine.sql(&sql, &[]).unwrap().value_at(0, 0),
                Some(&Value::Int(value))
            );
            let report = explain(&engine, &sql);
            check_access(&report, indexed, costs);
            if indexed {
                assert_eq!(report["Plan"]["Node Type"], "Index Only Scan", "{sql}");
                let node = report["Node Executions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|node| node.get("Index-only Rows").is_some())
                    .unwrap_or_else(|| panic!("missing projection for {sql}: {report}"));
                assert_eq!(node["Index-only Rows"], 1, "{sql}");
                assert_eq!(node["Heap Fetches"], 0, "{sql}");
                assert_eq!(
                    report["Plan"]["Heap Fetches"], node["Heap Fetches"],
                    "{sql}"
                );
            } else {
                assert_eq!(report["Plan"]["Node Type"], "Seq Scan", "{sql}");
            }
        }
    };
    check_integer(true, [0.17, 8.18]);
    engine.sql("ANALYZE int_target", &[]).unwrap();
    check_integer(false, [0.01, 5.21]);
    engine
        .sql(
            "INSERT INTO int_target SELECT i FROM generate_series(255,1022) AS g(i);
         ANALYZE int_target",
            &[],
        )
        .unwrap();
    check_integer(true, [0.29, 8.30]);
    engine.sql("VACUUM int_target", &[]).unwrap();
    check_integer(true, [0.29, 4.30]);
    engine.sql("SET enable_indexonlyscan=off", &[]).unwrap();
    let ordinary = explain(
        &engine,
        "SELECT k FROM int_target WHERE k=(SELECT -1::bigint)",
    );
    assert_eq!(ordinary["Plan"]["Node Type"], "Index Scan");
    assert_eq!(ordinary["Plan"]["Total Cost"], 8.30);
    assert!(ordinary["Plan"].get("Heap Fetches").is_none());
    assert!(ordinary["Node Executions"]
        .as_array()
        .unwrap()
        .iter()
        .all(|node| node.get("Index-only Rows").is_none()));
    engine.sql("RESET enable_indexonlyscan", &[]).unwrap();
    let broad = explain(&engine, "SELECT count(*) FROM a JOIN b ON b.id=a.b_id");
    assert!(
        broad["Plan"]["UQA Plan"]
            .to_string()
            .contains("strategy: Hash"),
        "{broad}"
    );
    engine.close().unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn runtime_lookups_preserve_sql_comparisons_and_statement_visibility(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("lookup-semantics.db"));
    engine.sql("CREATE TABLE target(k text, v integer); CREATE UNIQUE INDEX target_lookup ON target(k);
        CREATE TABLE keys(k text);
        INSERT INTO target VALUES ('a',1),('b',2),('c',3),(NULL,4);
        INSERT INTO keys VALUES ('a'),('a'),('b'),(NULL)", &[]).unwrap();
    let check = |query: &str, expected: &[i64]| {
        let rows = engine
            .sql(query, &[])
            .unwrap_or_else(|error| panic!("{query}: {error}"));
        let values: Vec<_> = (0..rows.rows.len())
            .map(|i| rows.value_at(i, 0).unwrap().clone())
            .collect();
        assert_eq!(
            values,
            expected.iter().copied().map(Value::Int).collect::<Vec<_>>(),
            "{query}"
        );
    };
    check(
        "SELECT v FROM target WHERE k IN (SELECT k FROM keys) ORDER BY v",
        &[1, 2],
    );
    check(
        "SELECT v FROM target WHERE k NOT IN (SELECT k FROM keys) ORDER BY v",
        &[],
    );
    check(
        "SELECT target.v FROM keys JOIN target ON keys.k=target.k ORDER BY target.v",
        &[1, 1, 2],
    );
    check("SELECT v FROM target t WHERE t.k=(SELECT q.k FROM keys q WHERE q.k=t.k LIMIT 1) ORDER BY v", &[1, 2]);
    check(
        "SELECT v FROM target t WHERE t.k IN (SELECT q.k FROM keys q WHERE q.k=t.k) ORDER BY v",
        &[1, 2],
    );
    check(
        "SELECT v FROM target t WHERE t.k=(SELECT k FROM keys WHERE false)",
        &[],
    );
    check(
        "SELECT v FROM target t WHERE t.k=(SELECT k FROM keys WHERE k IS NULL)",
        &[],
    );
    let cardinality = "SELECT v FROM target WHERE k=(SELECT k FROM keys)";
    engine.sql(&format!("EXPLAIN {cardinality}"), &[]).unwrap();
    check(&format!("{cardinality} LIMIT 0"), &[]);
    assert_eq!(
        engine.sql(cardinality, &[]).unwrap_err().sqlstate(),
        Some("21000")
    );
    engine.sql("SET plan_cache_mode=force_generic_plan; PREPARE key_lookup(text) AS SELECT v FROM target WHERE k=(SELECT $1)", &[]).unwrap();
    check("EXECUTE key_lookup('a')", &[1]);
    check("EXECUTE key_lookup('b')", &[2]);
    engine.sql("BEGIN; UPDATE target SET k='d' WHERE v=1; INSERT INTO keys VALUES('d'); DELETE FROM target WHERE v=2", &[]).unwrap();
    check(
        "SELECT v FROM target WHERE k IN (SELECT k FROM keys) ORDER BY v",
        &[1],
    );
    engine.sql("ROLLBACK", &[]).unwrap();
    check(
        "SELECT v FROM target WHERE k IN (SELECT k FROM keys) ORDER BY v",
        &[1, 2],
    );
    engine
        .sql(
            "INSERT INTO keys SELECT 'other' || i FROM generate_series(1,100) g(i)",
            &[],
        )
        .unwrap();
    check(
        "SELECT v FROM target WHERE k IN (SELECT k FROM keys) ORDER BY v",
        &[1, 2],
    );
    engine.sql("CREATE TABLE empty_target(k text PRIMARY KEY); CREATE TABLE tagged(v integer, tag integer, k text UNIQUE);
        INSERT INTO tagged VALUES (10,1,'a'),(20,2,'b'); ANALYZE tagged", &[]).unwrap();
    assert_eq!(
        engine
            .sql(
                "SELECT k FROM empty_target WHERE k=(SELECT k FROM keys)",
                &[]
            )
            .unwrap_err()
            .sqlstate(),
        Some("21000")
    );
    check("SELECT t.v FROM (SELECT * FROM target WHERE v < 3) q JOIN tagged t ON t.k=q.k AND t.tag=q.v ORDER BY t.v", &[10,20]);
    check("WITH tagged(k,v) AS (VALUES ('a',8),('a',9)) SELECT tagged.v FROM target t JOIN tagged ON t.k=tagged.k WHERE t.k='a' ORDER BY tagged.v", &[8,9]);
    engine
        .sql(
            "CREATE TABLE partial_target(k text, active boolean, v integer);
        CREATE UNIQUE INDEX active_key ON partial_target(k) WHERE active;
        INSERT INTO partial_target VALUES ('a',true,1),('a',false,2)",
            &[],
        )
        .unwrap();
    check(
        "SELECT v FROM partial_target WHERE k=(SELECT k FROM target WHERE v=1) ORDER BY v",
        &[1, 2],
    );
    engine.close().unwrap();
}
