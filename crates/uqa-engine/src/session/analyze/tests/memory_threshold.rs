//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Engine, StatisticsRefresh};
use crate::SQLParam;
use uqa_core::Value;

#[test]
fn unbound_range_costs_do_not_collect_column_distributions() {
    let engine = Engine::new();
    engine.sql(
        "CREATE TABLE parcels(code text, part int, payload text, PRIMARY KEY(code,part));
         INSERT INTO parcels SELECT 'i'||g, g, repeat('x',1000) FROM generate_series(1,128) AS s(g)",
        &[],
    ).unwrap();
    let table = engine.try_table("public.parcels").unwrap().unwrap();
    assert!(table.column_stats.read().is_empty());
    let params = [SQLParam::Scalar(Value::Str("i66".into()))];
    for predicate in [
        "code > $1",
        "$1 >= code",
        "code > $1 ORDER BY code,part",
        "$1 >= code ORDER BY code,part",
    ] {
        for prefix in ["EXPLAIN", "EXPLAIN (ANALYZE, TIMING OFF)"] {
            let query = format!("{prefix} SELECT code,part FROM parcels WHERE {predicate} LIMIT 7");
            let plan = engine.sql(&query, &params).unwrap();
            assert!(
                plan.rows.iter().any(|row| matches!(&row["QUERY PLAN"],
                Value::Str(text) if text.contains("Index Only Scan using parcels_pkey"))),
                "{query}"
            );
            assert!(table.column_stats.read().is_empty(), "{query}");
        }
    }
    engine
        .sql("EXPLAIN SELECT code FROM parcels WHERE code > 'i66'", &[])
        .unwrap();
    assert!(!table.column_stats.read().is_empty());
}

fn analyzed_rows(engine: &Engine) -> Option<u64> {
    engine
        .column_stats_in_execution("growing", StatisticsRefresh::Maintained)
        .unwrap()
        .get("v")
        .map(|stats| stats.row_count)
}

#[test]
fn memory_statistics_wait_for_the_change_threshold_before_reanalyzing() {
    let engine = Engine::new();
    engine
        .sql(
            "CREATE TABLE growing (id INTEGER PRIMARY KEY, v INTEGER)",
            &[],
        )
        .unwrap();
    engine
        .sql(
            "INSERT INTO growing SELECT g, g FROM generate_series(1, 1000) AS g",
            &[],
        )
        .unwrap();
    // Missing statistics are collected when first planned.
    assert_eq!(analyzed_rows(&engine), Some(1000));
    // 100 changes stay below 50 + 10% of the 1000 analyzed rows.
    engine
        .sql(
            "INSERT INTO growing SELECT g, g FROM generate_series(1001, 1100) AS g",
            &[],
        )
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(1000));
    // The next 100 changes cross it.
    engine
        .sql("UPDATE growing SET v = -v WHERE id BETWEEN 1 AND 100", &[])
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(1100));
    // Rolled-back changes do not count toward the next analysis.
    engine.sql("BEGIN", &[]).unwrap();
    engine
        .sql("DELETE FROM growing WHERE id <= 600", &[])
        .unwrap();
    engine.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(analyzed_rows(&engine), Some(1100));
    // An explicit request still reports the current rows after any write.
    engine.sql("DELETE FROM growing WHERE id = 1", &[]).unwrap();
    assert_eq!(analyzed_rows(&engine), Some(1100));
    assert_eq!(engine.column_stats("growing").unwrap()["v"].row_count, 1099);
    assert_eq!(analyzed_rows(&engine), Some(1099));
}

#[test]
fn automatic_analysis_uses_the_committed_relation_options_in_memory() {
    let engine = Engine::new();
    engine.sql(
        "CREATE TABLE growing (id integer PRIMARY KEY, v integer)
            WITH (autovacuum_enabled=false, autovacuum_analyze_threshold=1, autovacuum_analyze_scale_factor=0.25);
         INSERT INTO growing SELECT g,g FROM generate_series(1,4) AS g", &[]
    ).unwrap();
    assert_eq!(analyzed_rows(&engine), None);
    engine
        .sql(
            "ANALYZE growing; INSERT INTO growing VALUES (5,5),(6,6),(7,7)",
            &[],
        )
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(4));
    engine
        .sql(
            "BEGIN; ALTER TABLE growing RESET (autovacuum_enabled); ROLLBACK",
            &[],
        )
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(4));
    engine
        .sql("ALTER TABLE growing RESET (autovacuum_enabled)", &[])
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(7));
    engine
        .sql("INSERT INTO growing VALUES (8,8),(9,9)", &[])
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(7));
    engine
        .sql("INSERT INTO growing VALUES (10,10)", &[])
        .unwrap();
    assert_eq!(analyzed_rows(&engine), Some(10));
}
