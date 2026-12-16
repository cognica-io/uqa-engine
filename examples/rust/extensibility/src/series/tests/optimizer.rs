//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Fixed cardinalities exercise real SQL planning and package-owned readers.
use super::instrumented::Instrumented;
use super::restore::Provider;
use super::*;
use serde_json::Value as JSON;

mod admission;

pub(super) const WINDOW: &str =
    "SELECT * FROM uqa_data_model.scan('readings','window',100,200,21::float8,22::float8)";
pub(super) const FULL: &str =
    "SELECT * FROM uqa_data_model.scan('readings','window',0,10000,0::float8,10000::float8)";
pub(super) const TIME: &str =
    "SELECT * FROM uqa_data_model.scan('readings','window',100,200,0::float8,10000::float8)";

fn reference() -> Engine {
    with_startup(startup().unwrap())
}
fn with_startup(startup: DatabaseStartup) -> Engine {
    let db = startup.in_memory().unwrap();
    initialize(&db);
    rows(&db, PUT);
    db
}
pub(super) fn initialize(db: &Engine) {
    rows(db, INSTALL);
    rows(
        db,
        r#"CALL uqa_data_model.create_instance('readings','telemetry.samples','{"expected_records":1000000,"time_span_ns":10000,"value_span":10000}')"#,
    );
}

fn explain(db: &Engine, query: &str) -> JSON {
    let plan = rows(db, &format!("EXPLAIN (FORMAT JSON) {query}"));
    let Value::Json(json) = &plan[0]["QUERY PLAN"] else {
        panic!("{plan:?}")
    };
    serde_json::from_str::<JSON>(json).unwrap()[0].take()
}
pub(super) fn access(db: &Engine, query: &str) -> JSON {
    let mut plan = explain(db, query);
    assert_eq!(
        plan["Physical Plans"][0]["Node Type"], "Model Scan",
        "{query}: {plan}"
    );
    plan["Physical Plans"][0].take()
}
#[test]
fn population_and_independent_windows_select_all_three_paths() {
    let trace = Instrumented::default();
    let db = with_startup(trace.startup());
    for (sql, section, candidates) in [
        (FULL, layout::SAMPLES, 1_000_000),
        (TIME, layout::TIMES, 10_000),
        (WINDOW, layout::VALUES, 100),
    ] {
        let node = access(&db, sql);
        assert_eq!(node["Package"], PACKAGE);
        assert_eq!(node["Access ID"], section.0.get(), "{node}");
        assert_eq!(node["Estimated Candidates"], candidates, "{node}");
        assert_eq!(node["Access Alternatives"], 3);
        assert!(trace.trace().selected.is_empty());
        assert!(!rows(&db, sql).is_empty());
        let traffic = trace.trace();
        assert_eq!(traffic.selected, [section]);
        assert_eq!(traffic.reads.first(), Some(&section));
        assert!(traffic
            .reads
            .iter()
            .all(|id| *id == section || *id == layout::SAMPLES));

        assert!(node["Rescan Cost"].as_f64().unwrap() > 0.);
        if section != layout::SAMPLES {
            assert_eq!(node["Rule ID"], section.0.get());
            assert!(node["Residual Cost"].as_f64().unwrap() > 0.);
        }
    }
    let data = rows(&db, FULL);
    assert_eq!(data.len(), 2);
    assert_eq!(rows(&db, TIME), data[..1]);
    assert_eq!(rows(&db, WINDOW), data[..1]);
    let residual = WINDOW.replace("100,200", "101,201");
    assert_eq!(access(&db, &residual)["Access ID"], layout::VALUES.0.get());
    assert!(rows(&db, &residual).is_empty());
    fails(&db, &WINDOW.replace("100,200", "201,100"), "22023");
    assert!(rows(&db, &WINDOW.replace("100,200", "200,200")).is_empty());
}

#[test]
fn generic_and_custom_estimates_observe_analyze_and_rollback() {
    let db = reference();
    rows(&db,"PREPARE ranges(bigint,bigint,float8,float8) AS SELECT * FROM uqa_data_model.scan('readings','window',$1,$2,$3,$4)");
    let execute = "EXECUTE ranges(100,200,21,22)";
    rows(&db, "SET plan_cache_mode=force_generic_plan");
    let generic = access(&db, execute);
    assert_eq!(generic["Unknown Arguments"], 4, "{generic}");
    assert_eq!(generic["Access ID"], layout::SAMPLES.0.get());
    assert_eq!(rows(&db, execute), rows(&db, QUERY));
    rows(&db, "SET plan_cache_mode=force_custom_plan");
    let custom = access(&db, execute);
    assert_eq!(custom["Unknown Arguments"], 0, "{custom}");
    assert_eq!(custom["Access ID"], layout::VALUES.0.get(), "{custom}");
    assert_eq!(rows(&db, execute), rows(&db, QUERY));
    rows(&db, "BEGIN");
    rows(&db, ANALYZE);
    assert_eq!(access(&db, FULL)["Estimated Candidates"], 2);
    rows(&db, "ROLLBACK");
    assert_eq!(access(&db, FULL)["Estimated Candidates"], 1_000_000);
}

fn mixed_sources(db: &Engine) {
    for sql in [
        "CREATE TABLE devices (key_id bigint, region_id bigint)",
        "CREATE TABLE regions (code bigint, name text)",
        "INSERT INTO devices SELECT n,n FROM generate_series(1,128) AS s(n)",
        "INSERT INTO regions SELECT n,'name' FROM generate_series(1,32) AS s(n)",
        "ANALYZE devices",
        "ANALYZE regions",
    ] {
        rows(db, sql);
    }
}
#[test]
fn changing_model_selectivity_changes_the_mixed_join_plan() {
    let db = reference();
    mixed_sources(&db);
    let join = |base: &str| {
        format!(
            "{} AS s JOIN devices d ON s.series_id=d.key_id JOIN regions r ON d.region_id=r.code",
            base.replace("SELECT *", "SELECT s.timestamp_ns,r.name")
        )
    };
    let broad = join(FULL);
    let narrow = join(WINDOW);
    let large = explain(&db, &broad);
    let small = explain(&db, &narrow);
    let path = |plan: &JSON| plan["Physical Plans"][0]["Plan Path"].clone();
    assert_eq!(path(&large), "Statement/Right", "{large}");
    assert_eq!(path(&small), "Statement/Left/Right", "{small}");
    assert_eq!(
        large["Physical Plans"][0]["Access ID"],
        layout::SAMPLES.0.get()
    );
    assert_eq!(
        small["Physical Plans"][0]["Access ID"],
        layout::VALUES.0.get()
    );
    let expected = rows(&db, &broad);
    assert_eq!(expected.len(), 2);
    let data = rows(&db, &narrow);
    assert_eq!(data.len(), 1);
    assert_eq!(data[0]["timestamp_ns"], Value::Int(100));
    assert!(expected.contains(&data[0]));
}
#[test]
fn required_order_changes_the_winner_and_preserves_ties() {
    let db = reference();
    rows(&db, MORE);
    let by_value = [20.25, 21.5, 22.0];
    for (clause, section, prefix, name, values) in [
        (
            "ORDER BY value,series_id,timestamp_ns,sequence",
            layout::VALUES,
            4,
            "value",
            by_value,
        ),
        (
            "ORDER BY timestamp_ns,series_id,sequence",
            layout::TIMES,
            3,
            "value",
            [21.5, 20.25, 22.0],
        ),
        (
            "as s(key_id,ts,seq,v) ORDER BY s.v",
            layout::VALUES,
            1,
            "v",
            by_value,
        ),
        (
            "ORDER BY value DESC",
            layout::SAMPLES,
            0,
            "value",
            [22., 21.5, 20.25],
        ),
        (
            "ORDER BY value,sequence",
            layout::SAMPLES,
            0,
            "value",
            by_value,
        ),
    ] {
        let sql = format!("{FULL} {clause}");
        let plan = access(&db, &sql);
        assert_eq!(plan["Access ID"], section.0.get(), "{plan}");
        assert_eq!(plan["Ordered Prefix"], prefix, "{plan}");
        assert_eq!(
            plan["Sort Cost"].as_f64().unwrap() > 0.,
            prefix == 0,
            "{plan}"
        );
        let data = rows(&db, &sql);
        assert_eq!(
            data.iter().map(|r| r[name].clone()).collect::<Vec<_>>(),
            values.map(Value::Float)
        );
        assert_eq!(rows(&db, &format!("{sql} OFFSET 1 LIMIT 1")), data[1..2]);
    }
}

#[test]
fn outer_bindings_rescan_the_same_access_without_losing_duplicates() {
    let trace = Instrumented::default();
    let db = with_startup(trace.startup());
    rows(&db,"CREATE TABLE intervals (lo bigint, hi bigint); INSERT INTO intervals VALUES (100,200),(100,200),(200,300),(100,100)");
    let sql="SELECT r.timestamp_ns FROM intervals i CROSS JOIN LATERAL uqa_data_model.scan('readings','window',i.lo,i.hi,21::float8,22::float8) r";
    let plan = access(&db, sql);
    assert_eq!(plan["Outer Arguments"], 2, "{plan}");
    assert_eq!(plan["Access ID"], layout::VALUES.0.get(), "{plan}");
    assert!(trace.trace().selected.is_empty());
    let data = rows(&db, sql);
    assert_eq!(data.len(), 2);
    assert!(data
        .iter()
        .all(|row| row["timestamp_ns"] == Value::Int(100)));
    assert_eq!(trace.trace().selected, [layout::VALUES; 4]);
    rows(&db, "INSERT INTO intervals VALUES (201,200)");
    fails(&db, sql, "22023");
}

#[rstest::rstest]
fn a_cached_plan_tracks_statistics_publication_and_rollback(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKV,
        Provider::Redb
    )]
    provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider
        .open(&dir.path().join("prepared"), startup().unwrap())
        .unwrap();
    initialize(&db);
    rows(&db, PUT);
    rows(&db, "SET plan_cache_mode=force_generic_plan");
    rows(&db, &format!("PREPARE fixed AS {FULL}"));
    let statement = "EXECUTE fixed";
    for (cmd, count) in [
        ("BEGIN", 1_000_000),
        (ANALYZE, 2),
        ("ROLLBACK", 1_000_000),
        ("BEGIN; SAVEPOINT original; SAVEPOINT later", 1_000_000),
        (ANALYZE, 2),
        ("RELEASE later", 2),
        ("ROLLBACK TO original", 1_000_000),
        (ANALYZE, 2),
        ("ROLLBACK TO original", 1_000_000),
        ("COMMIT", 1_000_000),
        (ANALYZE, 2),
        (MORE, 2),
        (ANALYZE, 3),
        ("BEGIN; SAVEPOINT unhealthy", 3),
        (REMOVE, 3),
        (ANALYZE, 2),
    ] {
        rows(&db, cmd);
        let plan = access(&db, statement);
        assert_eq!(plan["Estimated Candidates"], count, "{cmd} {plan}");
        assert_eq!(rows(&db, statement), rows(&db, FULL), "{cmd}");
    }
    fails(&db, "SELECT 1 / 0", "22012");
    rows(&db, "ROLLBACK TO unhealthy");
    assert_eq!(access(&db, statement)["Estimated Candidates"], 3);
    assert_eq!(rows(&db, statement).len(), 3);
    rows(&db, "COMMIT");
}

#[test]
fn all_explain_renderers_describe_the_bound_access_without_a_read() {
    let trace = Instrumented::default();
    let db = with_startup(trace.startup());
    for format in ["TEXT", "JSON", "XML", "YAML"] {
        let result = rows(&db, &format!("EXPLAIN (FORMAT {format}) {WINDOW}"));
        let document = format!("{result:?}");
        assert!(document.contains(PACKAGE), "{format} {document}");
        assert!(
            document.contains("Half-open interval"),
            "{format} {document}"
        );
        assert!(trace.trace().reads.is_empty());
    }
}

#[test]
fn a_dictionary_point_key_can_be_prepared_or_rebound_on_every_call() {
    use crate::dictionary;
    let db = dictionary::startup().unwrap().in_memory().unwrap();
    dictionary::run(&db).unwrap();
    let expected = rows(&db, dictionary::FIND_ITEM);
    rows(
        &db,
        "PREPARE weights(bigint) AS SELECT * FROM uqa_data_model.scan('catalogue','find',$1)",
    );
    for (mode, bytes) in [
        ("force_generic_plan", 0),
        ("force_custom_plan", size_of::<i64>()),
    ] {
        rows(&db, &format!("SET plan_cache_mode = {mode}"));
        for item in [-8, i64::MAX, -8] {
            let sql = format!("EXECUTE weights({item})");
            let plan = access(&db, &sql);
            assert_eq!(plan["Access Payload Bytes"], bytes, "{mode} {plan}");
            assert_eq!(plan["Predicate"], "Equality");
            let actual = rows(&db, &sql);
            if item == -8 {
                assert_eq!(actual, expected);
            } else {
                assert!(actual.is_empty());
            }
        }
    }
}

#[test]
fn a_partial_order_has_a_residual_sort() {
    let db = reference();
    let plan = access(
        &db,
        &format!("{TIME} AS m ORDER BY m.timestamp_ns, (m.value+1)"),
    );
    assert_eq!(plan["Ordered Prefix"], 1, "{plan}");
    assert!(plan["Sort Cost"].as_f64().unwrap() > 0., "{plan}");
    let ordered = access(&db, &format!("{TIME} AS m ORDER BY m.timestamp_ns"));
    assert_eq!(ordered["Sort Cost"], 0.0, "{ordered}");
}

#[test]
fn a_correlated_parameter_expression_depends_on_the_outer_row() {
    let db = reference();
    rows(
        &db,
        "CREATE TABLE bounds (lo bigint); INSERT INTO bounds VALUES (100),(200)",
    );
    rows(&db, "SET plan_cache_mode=force_generic_plan");
    rows(&db, "PREPARE ranged(bigint,bigint) AS SELECT r.timestamp_ns FROM bounds b CROSS JOIN LATERAL uqa_data_model.scan('readings','window',b.lo+$1,$2,0::float8,99::float8) r");
    let sql = "EXECUTE ranged(0,300)";
    let plan = access(&db, sql);
    assert_eq!(plan["Outer Arguments"], 1, "{plan}");
    assert_eq!(plan["Unknown Arguments"], 1, "{plan}");
    assert_eq!(rows(&db, sql).len(), 3);
}

#[rstest::rstest]
fn prepared_model_access_follows_another_sessions_committed_statistics(
    #[values(Provider::SQLiteNative, Provider::SQLiteKV, Provider::Redb)] provider: Provider,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = provider
        .open(&dir.path().join("publication"), startup().unwrap())
        .unwrap();
    initialize(&db);
    rows(&db, PUT);
    rows(&db, "SET plan_cache_mode=force_generic_plan");
    rows(&db, &format!("PREPARE fixed AS {FULL}"));
    let sql = "EXECUTE fixed";
    assert_eq!(rows(&db, sql).len(), 2);
    assert_eq!(access(&db, sql)["Estimated Candidates"], 1_000_000);
    let writer = db.new_session().unwrap();
    for (command, expected) in [("ROLLBACK", 1_000_000), ("COMMIT", 2)] {
        rows(&writer, "BEGIN");
        rows(&writer, ANALYZE);
        rows(&writer, command);
        for _ in 0..2 {
            assert_eq!(rows(&db, sql), rows(&db, FULL));
            let plan = access(&db, sql);
            assert_eq!(plan["Estimated Candidates"], expected, "{command} {plan}");
        }
    }
}
