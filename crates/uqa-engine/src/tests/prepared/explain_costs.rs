//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;

fn json(engine: &Engine, sql: &str) -> serde_json::Value {
    let result = engine
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    let Value::Json(text) = result.value_at(0, 0).unwrap() else {
        panic!("EXPLAIN JSON carrier");
    };
    serde_json::from_str(text).unwrap()
}

fn plan_lines(engine: &Engine, sql: &str) -> String {
    let result = engine
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
    result
        .rows
        .iter()
        .map(|row| match &row["QUERY PLAN"] {
            Value::Str(text) | Value::Json(text) => text.as_str(),
            other => panic!("unexpected EXPLAIN carrier {other:?}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn costs_visibility_and_fixed_sql_widths_match_postgresql(#[case] provider: Provider) {
    let reference: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tests/parity/pg18/explain_costs.expected.json"
    ))
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("explain-costs.db"));
    for case in reference["cases"].as_array().unwrap() {
        let sql = case["sql"].as_str().unwrap();
        let text = plan_lines(&engine, sql);
        let enabled = case["costs"].as_bool().unwrap();
        match case["format"].as_str().unwrap() {
            "JSON" => {
                let document: serde_json::Value = serde_json::from_str(&text).unwrap();
                let plan = &document[0]["Plan"];
                for key in ["Startup Cost", "Total Cost", "Plan Rows", "Plan Width"] {
                    assert_eq!(plan.get(key).is_some(), enabled, "{sql}: {key}");
                }
                if enabled {
                    assert_eq!(plan["Plan Width"], case["width"], "{sql}");
                    assert_eq!(plan["Plan Rows"].as_f64(), case["rows"].as_f64(), "{sql}");
                    let start = plan["Startup Cost"].as_f64().unwrap();
                    let total = plan["Total Cost"].as_f64().unwrap();
                    assert!(start.is_finite() && start >= 0.0 && total >= start);
                }
            }
            "TEXT" => {
                assert_eq!(text.contains("cost="), enabled, "{sql}");
                if enabled {
                    assert!(
                        text.contains(&format!(" rows={} width={}", case["rows"], case["width"])),
                        "{sql}: {text}"
                    );
                }
            }
            "XML" => {
                uqa_sql::xml::validate(&text, uqa_sql::xml::XMLOption::Document).unwrap();
                for key in ["Startup-Cost", "Total-Cost", "Plan-Rows", "Plan-Width"] {
                    assert_eq!(text.contains(&format!("<{key}>")), enabled, "{sql}");
                }
                if enabled {
                    assert!(
                        text.contains(&format!("<Plan-Width>{}</Plan-Width>", case["width"])),
                        "{sql}"
                    );
                }
            }
            "YAML" => {
                for key in ["Startup Cost", "Total Cost", "Plan Rows", "Plan Width"] {
                    assert_eq!(text.contains(key), enabled, "{sql}");
                }
                if enabled {
                    assert!(
                        text.contains(&format!("Plan Width: {}", case["width"])),
                        "{sql}: {text}"
                    );
                }
            }
            _ => unreachable!(),
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn estimates_use_native_statistics_without_invoking_the_query(#[case] provider: Provider) {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("explain-cost-statistics.db"));
    engine.drive_statistics_manually();
    engine.sql("CREATE TABLE cost_items (id integer); INSERT INTO cost_items SELECT generate_series(1,100)", &[]).unwrap();
    let estimate = "EXPLAIN (FORMAT JSON) SELECT id FROM cost_items";
    // PostgreSQL 18.4 estimates a fresh integer heap from its physical width.
    let fresh = json(&engine, estimate);
    assert_eq!(fresh[0]["Plan"]["Plan Rows"].as_f64(), Some(2550.0));
    engine.sql("ANALYZE cost_items", &[]).unwrap();
    let scan = json(&engine, estimate);
    let limited = json(
        &engine,
        "EXPLAIN (FORMAT JSON) SELECT id FROM cost_items LIMIT 4 OFFSET 2",
    );
    assert_eq!(scan[0]["Plan"]["Plan Rows"].as_f64(), Some(100.0));
    assert_eq!(limited[0]["Plan"]["Plan Rows"].as_f64(), Some(4.0));
    assert_eq!(scan[0]["Plan"]["Plan Width"], 4);
    assert!(
        limited[0]["Plan"]["Total Cost"].as_f64().unwrap()
            < scan[0]["Plan"]["Total Cost"].as_f64().unwrap()
    );
    let sorted = json(
        &engine,
        "EXPLAIN (FORMAT JSON) SELECT id FROM cost_items ORDER BY -id",
    );
    assert!(sorted[0]["Plan"]["Startup Cost"].as_f64().unwrap() > 0.0);
    engine
        .sql("PREPARE cost_input (smallint) AS SELECT $1, true", &[])
        .unwrap();
    assert_eq!(
        json(&engine, "EXPLAIN (FORMAT JSON) EXECUTE cost_input(4)")[0]["Plan"]["Plan Width"],
        3
    );
    assert_eq!(
        json(
            &engine,
            "EXPLAIN (GENERIC_PLAN, FORMAT JSON) SELECT $2::bigint"
        )[0]["Plan"]["Plan Width"],
        8
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    engine
        .register_scalar_function("cost_effect", move |_: &[Value]| {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(Value::Int(7))
        })
        .unwrap();
    for options in ["COSTS TRUE", "COSTS FALSE"] {
        json(
            &engine,
            &format!("EXPLAIN ({options}, FORMAT JSON) SELECT cost_effect()"),
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }
    json(
        &engine,
        "EXPLAIN (ANALYZE, FORMAT JSON) SELECT cost_effect()",
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    engine.sql("BEGIN; EXPLAIN (FORMAT JSON) INSERT INTO cost_items VALUES (101) RETURNING id; ROLLBACK", &[]).unwrap();
    assert_eq!(
        engine
            .sql("SELECT count(*) FROM cost_items", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&Value::Int(100))
    );
}

fn check_access(expected: &serde_json::Value, plan: &serde_json::Value, sql: &str) {
    for field in [
        "Node Type",
        "Relation Name",
        "Alias",
        "Schema",
        "Index Name",
        "Scan Direction",
        "Index Cond",
        "Recheck Cond",
        "Sort Key",
        "Filter",
        "Parent Relationship",
    ] {
        assert_eq!(
            plan.get(field),
            expected.get(field),
            "{field} for {sql}\n{plan}"
        );
    }
    let children = |node: &serde_json::Value| node["Plans"].as_array().map_or(0, Vec::len);
    assert_eq!(children(plan), children(expected), "{sql}\n{plan}");
    for i in 0..children(expected) {
        check_access(&expected["Plans"][i], &plan["Plans"][i], sql);
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn explain_access_matches_postgresql(#[case] provider: Provider) {
    let reference: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../tests/parity/pg18/explain_access.expected.json"
    ))
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("access.db"));
    engine.drive_statistics_manually();
    for case in reference["cases"].as_array().unwrap() {
        let sql = case["sql"].as_str().unwrap();
        if let Some(rows) = case.get("index_counters") {
            let result = engine.sql(sql, &[]).unwrap();
            let expected = rows.as_array().unwrap();
            assert_eq!(result.rows.len(), expected.len(), "{sql}");
            for (record, row) in result.rows.iter().zip(expected) {
                assert_eq!(
                    record["indexrelname"],
                    Value::Str(row[0].as_str().unwrap().into())
                );
                for (i, field) in ["idx_scan", "idx_tup_read", "idx_tup_fetch"]
                    .iter()
                    .enumerate()
                {
                    assert_eq!(
                        record[*field],
                        Value::Int(row[i + 1].as_i64().unwrap()),
                        "{record:?}"
                    );
                }
            }
            continue;
        }
        let Some(expected) = case.get("plan") else {
            engine
                .sql(sql, &[])
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
            continue;
        };
        let explanation = json(&engine, sql);
        let document = &explanation[0];
        check_access(expected, &document["Plan"], sql);
        if let Some(rows) = case.get("projected_rows") {
            let executions = document["Node Executions"].as_array().unwrap();
            let observed = executions
                .iter()
                .find(|node| node.get("Index-only Rows").is_some())
                .unwrap_or_else(|| panic!("{sql}\n{document}"));
            assert_eq!(observed["Index-only Rows"].as_f64(), rows.as_f64());
            assert_eq!(observed["Heap Fetches"], 0);
            assert_eq!(
                document["Plan"]["Heap Fetches"], observed["Heap Fetches"],
                "{sql}"
            );
        }
    }
    let locked = json(&engine,"EXPLAIN (ANALYZE, FORMAT JSON, TIMING OFF) SELECT id FROM shipments WHERE id = 12 FOR UPDATE");
    let parent = &locked[0]["Plan"];
    assert_eq!(parent["Node Type"], "LockRows");
    let reader = &parent["Plans"][0];
    assert_eq!(reader["Node Type"], "Index Scan");
    assert_eq!(reader["Actual Rows"], 1);
    assert_eq!(reader["Actual Loops"], 1);
    assert!(reader.get("Heap Fetches").is_none());
    for format in ["TEXT", "JSON", "XML", "YAML"] {
        for costs in ["ON", "OFF"] {
            let sql = format!("EXPLAIN (COSTS {costs}, FORMAT {format}) SELECT id FROM shipments ORDER BY id DESC LIMIT 3");
            let text = plan_lines(&engine, &sql);
            for field in ["order_by=1", "limit=3"] {
                assert!(text.contains(field), "{sql}: {text}");
            }
        }
    }
    for format in ["TEXT", "XML", "YAML"] {
        let query = format!(
            "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT {format})
                   SELECT s.id FROM shipments s WHERE s.id = 12 LIMIT 1 FOR UPDATE"
        );
        let text = plan_lines(&engine, &query);
        for field in [
            "Limit",
            "LockRows",
            "Index Scan",
            "shipments_pkey",
            "(id = 12)",
        ] {
            assert!(text.contains(field), "{format}: {text}");
        }
        let query = format!(
            "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT {format})
                   SELECT id FROM shipments WHERE id = 12"
        );
        let text = plan_lines(&engine, &query);
        for field in [
            "Index Only Scan",
            "shipments_pkey",
            "Index-only Rows",
            "Heap Fetches",
        ] {
            let expected = if format == "XML" {
                field.replace(' ', "-")
            } else {
                field.to_string()
            };
            assert!(
                text.contains(&expected) || text.contains(field),
                "{format}: {text}"
            );
        }
    }
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn explain_access_after_reopen_counts_document_fallbacks(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cold.db");
    let observe = |db: &Engine, field: &str, projected: u64, fetched: u64| {
        let doc = json(
            db,
            &format!(
                "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, FORMAT JSON)
               SELECT {field} FROM shipments WHERE details = 'Paris'"
            ),
        );
        let plan = &doc[0]["Plan"];
        let expected = if field == "details" {
            "Index Only Scan"
        } else {
            "Index Scan"
        };
        assert_eq!(plan["Node Type"], expected);
        assert_eq!(plan["Index Name"], "by_destination");
        let reads = doc[0]["Node Executions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node.get("Index-only Rows").is_some())
            .unwrap();
        assert_eq!(reads["Index-only Rows"], projected);
        assert_eq!(reads["Heap Fetches"], fetched);
    };
    {
        let db = provider.open(&path);
        db.sql(
            "CREATE TABLE shipments(id int PRIMARY KEY, details text);
                INSERT INTO shipments VALUES(1,'Paris'),(2,'Busan');
                INSERT INTO shipments SELECT i, 'destination-' || i::text FROM generate_series(3,1000) AS g(i);
                CREATE INDEX by_destination ON shipments(details);
                ANALYZE shipments",
            &[],
        )
        .unwrap();
        observe(&db, "details", 1, 0);
    }
    let db = provider.open(&path);
    // A lookup can load the predicate's postings. It must not load
    // a different index just to project a column from it.
    let table = db.table("shipments").unwrap().unwrap();
    let canonical = db
        .try_resolve_query_table_name("shipments")
        .unwrap()
        .unwrap();
    let durable = db
        .persistent_value_index_backend(&table)
        .unwrap()
        .probe_btree_index_equal(
            &canonical,
            &uqa_storage::ValueIndexKey::Column("details".into()),
            &Value::Str("Paris".into()),
        )
        .unwrap()
        .is_some();
    let held = || crate::tests::index_columns::held_fields(&db, "shipments");
    assert!(held().is_empty());
    observe(&db, "id", 0, 1);
    let projected = u64::from(!durable);
    assert_eq!(held().iter().any(|(name, _)| name == "details"), !durable);
    observe(&db, "details", projected, u64::from(durable));
    observe(&db, "id", 0, 1);
    assert!(!held().iter().any(|(name, _)| name == "id"));
}
