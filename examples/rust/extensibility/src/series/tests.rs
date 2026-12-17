//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_engine::Engine;
use uqa_sql::ResultRow;

mod exact;
mod instrumented;
mod optimizer;
mod restore;

const ALL: &str =
    "SELECT * FROM uqa_data_model.scan('readings','range',7,99,201) ORDER BY timestamp_ns,sequence";
const VALUES:&str="SELECT * FROM uqa_data_model.scan('readings','by_value',7,99,201, -1.0::float8,23.0::float8) ORDER BY timestamp_ns,sequence";
const COUNT: &str = "SELECT total FROM uqa_data_model.scan('readings','count_samples')";
const ANALYZE: &str = "CALL uqa_data_model.analyze_instance('readings')";
const STATS: &str = "SELECT * FROM uqa_data_model.statistics() ORDER BY section_id";
const UPGRADE: &str = "CALL uqa_data_model.upgrade_instance('readings',2,'{}')";
const REMOVE: &str = r#"CALL uqa_data_model.apply('readings','delete_samples','[{"series_id":7,"timestamp_ns":100,"sequence":0}]')"#;
const MORE: &str = r#"CALL uqa_data_model.apply('readings','append','[{"series_id":7,"timestamp_ns":100,"sequence":1,"value":20.25}]')"#;
const GRADED: &str = r#"CALL uqa_data_model.apply('readings','append','[{"series_id":7,"timestamp_ns":100,"sequence":2,"value":0,"quality":8}]')"#;

fn rows(db: &Engine, query: &str) -> Vec<ResultRow> {
    db.sql(query, &[])
        .unwrap_or_else(|err| panic!("{query} {err:?}"))
        .rows
}
fn fails(db: &Engine, query: &str, state: &str) {
    let error = db.sql(query, &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some(state), "{query} {error:?}");
}
fn database() -> Engine {
    let db = startup().unwrap().in_memory().unwrap();
    run(&db).unwrap();
    db
}

fn observed(db: &Engine) -> (Vec<ResultRow>, Vec<ResultRow>) {
    let data = rows(db, ALL);
    assert_eq!(data, rows(db, VALUES));
    assert_eq!(
        rows(db, COUNT)[0]["total"],
        Value::Int(i64::try_from(data.len()).unwrap())
    );
    (data, rows(db, STATS))
}

#[test]
fn both_indexes_and_counter_follow_mixed_sql_savepoints() {
    let db = database();
    rows(
        &db,
        "CREATE TABLE devices (id bigint, label text); INSERT INTO devices VALUES (7, 'sensor')",
    );
    let start = observed(&db);
    assert_eq!(start.0.len(), 2);
    rows(&db, "BEGIN; SAVEPOINT first");
    rows(&db, "UPDATE devices SET label='changed'");
    rows(&db, MORE);
    assert_eq!(observed(&db).0.len(), 3);
    rows(&db, REMOVE);
    assert_eq!(observed(&db).0[0]["sequence"], Value::Int(1));
    rows(&db, "ROLLBACK TO first; COMMIT");
    assert_eq!(observed(&db), start);
    let joined = rows(
        &db,
        "SELECT d.label,r.value FROM devices d CROSS JOIN LATERAL
                uqa_data_model.scan('readings','range',d.id,100,200) r",
    );
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0]["label"], Value::Str("sensor".into()));
    assert_eq!(joined[0]["value"], Value::Float(21.5));
    rows(
        &db,
        "PREPARE windowed AS SELECT * FROM uqa_data_model.scan('readings','range',$1,$2,$3)",
    );
    for mode in ["force_generic_plan", "force_custom_plan"] {
        rows(&db, &format!("SET plan_cache_mode = {mode}"));
        assert_eq!(rows(&db, "EXECUTE windowed(7,100,200)"), rows(&db, QUERY));
        assert!(rows(&db, "EXECUTE windowed(7,200,200)").is_empty());
        assert!(rows(&db, "EXECUTE windowed(8,100,201)").is_empty());
    }
}

#[test]
fn late_batch_errors_leave_no_primary_secondary_or_count_changes() {
    let db = database();
    let before = observed(&db);
    for statement in [
        r#"CALL uqa_data_model.apply('readings','append',
        '[{"series_id":7,"timestamp_ns":100,"sequence":9,"value":20},
          {"series_id":7,"timestamp_ns":100,"sequence":-1,"value":10}]')"#,
        r#"CALL uqa_data_model.apply('readings','delete_samples',
        '[{"series_id":7,"timestamp_ns":200,"sequence":0},
          {"series_id":7,"timestamp_ns":200,"sequence":6}]')"#,
        GRADED,
        "SELECT * FROM uqa_data_model.scan('readings','range',7,200,100)",
    ] {
        fails(&db, statement, "22023");
        assert_eq!(observed(&db), before);
    }
}

#[test]
fn upgrade_rebuilds_secondary_entries_and_retains_old_rows() {
    let db = database();
    rows(&db, ANALYZE);
    let before = observed(&db);
    assert_eq!(before.1.len(), 4);
    rows(&db, "BEGIN; SAVEPOINT old_format");
    rows(&db, UPGRADE);
    assert!(observed(&db).1.is_empty());
    rows(&db, GRADED);
    let data = observed(&db).0;
    assert_eq!(data.len(), 3);
    assert_eq!(data[0]["quality"], Value::Null);
    assert_eq!(data[1]["quality"], Value::Int(8));
    rows(&db, "ROLLBACK TO old_format; COMMIT");
    assert_eq!(observed(&db), before);
}

#[test]
fn index_order_and_value_residuals_cover_signed_keys_and_zero() {
    use super::codec::{value_bound, Identity};
    let mut previous = None;
    for number in [i64::MIN, -1, 0, 1, i64::MAX] {
        let id = Identity {
            series: number,
            time: number,
            sequence: 0,
        };
        assert_eq!(
            Identity::decode(layout::ORIGINAL, layout::SAMPLES, &id.primary()).unwrap(),
            id
        );
        assert!(previous.is_none_or(|key| key < id.primary()));
        previous = Some(id.primary());
    }
    assert_eq!(value_bound(0.0), value_bound(-0.0));
    for pair in [-f64::MAX, -1.0, -0.0, 1.0, f64::MAX].windows(2) {
        assert!(value_bound(pair[0]) < value_bound(pair[1]));
    }
    let db = database();
    let qualified = "SELECT * FROM uqa_data_model.scan('readings','by_value',7,100,200, 21.0::float8,23.0::float8)";
    assert_eq!(rows(&db, qualified), rows(&db, QUERY));
    assert!(rows(&db,"SELECT * FROM uqa_data_model.scan('readings','by_value',7,100,201, 20.0::float8,21.5::float8)").is_empty());
}

#[test]
fn cached_and_fresh_cursors_admit_model_locks_in_read_only_queries() {
    let db = database();
    let expected = rows(&db, ALL);
    rows(
        &db,
        "CREATE VIEW recent AS SELECT * FROM uqa_data_model.scan('readings','range',7,99,201)",
    );
    for query in [
        ALL.to_owned(),
        "SELECT * FROM recent ORDER BY timestamp_ns,sequence".to_owned(),
        "SELECT * FROM ROWS FROM (uqa_data_model.scan('readings','range',7,99,201)) s WHERE series_id=7 ORDER BY timestamp_ns,sequence".to_owned(),
    ] {
        for _ in 0..2 {
            let result = db.sql_cursor(&query, &[]).unwrap_or_else(|err| panic!("{query} {err:?}"));
            assert_eq!(result.flat_map(|batch| batch.unwrap().into_rows()).collect::<Vec<_>>(),expected);
            assert_eq!(rows(&db,&query),expected);
        }
        rows(&db,"BEGIN READ ONLY");
        assert_eq!(rows(&db,&query),expected);
        rows(&db,"COMMIT");
    }
}

#[test]
fn cursor_preserves_its_completed_query_across_rename_and_drop() {
    let db = database();
    let expected = rows(&db, ALL);
    let cursor = db.sql_cursor(ALL, &[]).unwrap();
    rows(
        &db,
        "CALL uqa_data_model.rename_instance('readings','archived')",
    );
    rows(&db, CREATE);
    rows(&db, "CALL uqa_data_model.drop_instance('archived')");
    assert!(rows(&db, ALL).is_empty());
    assert_eq!(
        cursor
            .flat_map(|batch| batch.unwrap().into_rows())
            .collect::<Vec<_>>(),
        expected
    );
}

#[test]
fn operation_grants_are_checked_on_each_execute() {
    let db = database();
    rows(&db, "CREATE ROLE analyst");
    rows(
        &db,
        "PREPARE selected AS SELECT * FROM uqa_data_model.scan('readings','range',7,100,200)",
    );
    rows(&db, "SET ROLE analyst");
    fails(&db, "EXECUTE selected", "42501");
    rows(&db, "RESET ROLE");
    rows(
        &db,
        "CALL uqa_data_model.grant_operation('readings','range','analyst')",
    );
    rows(&db, "SET ROLE analyst");
    assert_eq!(rows(&db, "EXECUTE selected").len(), 1);
    fails(&db, MORE, "42501");
    rows(&db, "RESET ROLE");
    rows(
        &db,
        "CALL uqa_data_model.revoke_operation('readings','range','analyst')",
    );
    rows(&db, "SET ROLE analyst");
    fails(&db, "EXECUTE selected", "42501");
}

#[test]
fn model_configuration_requires_a_json_object() {
    let db = database();
    for bad in ["[]", "[null]", "false", "null", r#"{"bad":0}"#] {
        fails(
            &db,
            &format!("CALL uqa_data_model.create_instance('bad','telemetry.samples','{bad}')"),
            "22023",
        );
        fails(
            &db,
            &format!("CALL uqa_data_model.upgrade_instance('readings',2,'{bad}')"),
            "22023",
        );
    }
    rows(&db, UPGRADE);
}

#[test]
fn deletion_rejects_even_null_payload_fields() {
    let db = database();
    let before = observed(&db);
    for field in ["value", "quality"] {
        let command = REMOVE.replace(
            "\"sequence\":0",
            &format!("\"sequence\":0,\"{field}\":null"),
        );
        fails(&db, &command, "22023");
        assert_eq!(observed(&db), before);
    }
    rows(&db, REMOVE);
    assert_eq!(rows(&db, COUNT)[0]["total"], Value::Int(1));
}

#[test]
fn decimal_sample_rounds_to_the_nearest_binary64_value() {
    let db = database();
    let decimal = "1.0000000000000003";
    rows(&db, &MORE.replace("20.25", decimal));
    let expected = decimal.parse::<f64>().unwrap();
    let stored = rows(
        &db,
        "SELECT value FROM uqa_data_model.scan('readings','range',7,100,101) WHERE sequence=1",
    );
    assert_eq!(stored[0]["value"], Value::Float(expected));
    let indexed = rows(&db,"SELECT value FROM uqa_data_model.scan('readings','by_value',7,100,101,1::float8,1.0000000000000004::float8)");
    assert_eq!(indexed, stored);
}

#[test]
fn a_series_range_does_not_spend_steps_on_peers_at_the_same_time() {
    let mut descriptor = manifest();
    let steps = NonZeroU32::new(8).unwrap();
    descriptor.extensions[0].models[0].limits.steps = steps;
    let db = configured(MODEL, descriptor, Series, b"bounded series")
        .unwrap()
        .in_memory()
        .unwrap();
    run(&db).unwrap();
    for series in 10..10 + steps.get() {
        rows(
            &db,
            &format!(
                r#"CALL uqa_data_model.apply('readings','append','[{{"series_id":{series},"timestamp_ns":100,"sequence":0,"value":0}}]')"#
            ),
        );
    }
    assert_eq!(rows(&db, QUERY).len(), 1);
}
