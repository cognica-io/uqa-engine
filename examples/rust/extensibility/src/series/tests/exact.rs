//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exercise domain identity in the same read, index and migration paths
//! used by finite binary64 series. The reference uses integer cross products.

use super::{
    fails,
    restore::{compare_images, Provider},
    rows, ANALYZE, COUNT, REMOVE, UPGRADE,
};
use crate::rational;
use uqa_core::{memory::ProductionControl, Value};
use uqa_engine::{DatabaseStartup, Engine};
use uqa_sql::ResultRow;

const CREATE: &str = "CALL uqa_data_model.create_instance('readings','rational.samples','{}')";
const EXACT: &str = "CALL uqa_data_model.upgrade_instance('readings',3,'{}')";
const INITIAL: &str = r#"CALL uqa_data_model.apply('readings','append',
    '[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":21.5},
      {"series_id":7,"timestamp_ns":101,"sequence":0,"value":0.1},
      {"series_id":7,"timestamp_ns":102,"sequence":0,"value":-0.0}]')"#;
const EXTRA: &str = r#"CALL uqa_data_model.apply('readings','append',
    '[{"series_id":7,"timestamp_ns":103,"sequence":0,"value":"-6/8","quality":8},
      {"series_id":7,"timestamp_ns":103,"sequence":1,"value":"1/10"},
      {"series_id":7,"timestamp_ns":104,"sequence":0,"value":"6/-8"}]')"#;
const READ: &str = "SELECT timestamp_ns,sequence,value::text AS v,pg_typeof(value)::text AS kind FROM uqa_data_model.scan('readings','range',7,100,105) ORDER BY timestamp_ns,sequence";
const ORDERED: &str = "SELECT timestamp_ns,sequence,value::text AS v,quality FROM uqa_data_model.scan('readings','by_value',7,100,105,'-1'::rational,'1'::rational)";

fn startup() -> DatabaseStartup {
    DatabaseStartup::default().with_extensions(rational::registry().unwrap())
}
fn initial(db: &Engine) {
    for command in [
        "CREATE EXTENSION rational",
        rational::ORDER_SQL,
        CREATE,
        INITIAL,
    ] {
        rows(db, command);
    }
}
fn check(db: &Engine) -> Vec<ResultRow> {
    let result = rows(db, READ);
    assert_eq!(
        rows(db, COUNT)[0]["total"],
        Value::Int(i64::try_from(result.len()).unwrap())
    );
    if result[0]["timestamp_ns"] == Value::Int(100) {
        assert_eq!(result.len(), 3);
        assert_eq!(result[0]["kind"], Value::Str("double precision".into()));
    } else {
        assert_eq!(result.len(), 5);
        assert!(result
            .iter()
            .all(|r| r["kind"] == Value::Str("rational".into())));
        assert_eq!(
            result[0]["v"],
            Value::Str("3602879701896397/36028797018963968".into())
        );
        assert_eq!(result[1]["v"], Value::Str("0/1".into()));
        let indexed = rows(db, ORDERED);
        let sorted = rows(db, "SELECT timestamp_ns,sequence,value::text AS v,quality FROM uqa_data_model.scan('readings','range',7,100,105) ORDER BY value,timestamp_ns,sequence");
        assert_eq!(indexed, sorted);
        assert_eq!(
            indexed.iter().map(|r| r["v"].clone()).collect::<Vec<_>>(),
            [
                "-3/4",
                "-3/4",
                "0/1",
                "1/10",
                "3602879701896397/36028797018963968"
            ]
            .map(|s| Value::Str(s.into()))
        );
        assert_eq!(indexed[0]["quality"], Value::Int(8));
        assert_eq!(indexed[1]["quality"], Value::Null);
        let subset = rows(db, "SELECT timestamp_ns FROM uqa_data_model.scan('readings','by_value',7,100,104,'1/10'::rational,'3602879701896397/36028797018963968'::rational)");
        assert_eq!(subset.len(), 1);
        assert_eq!(subset[0]["timestamp_ns"], Value::Int(103));
    }
    result
}

#[rstest::rstest]
fn exact_rows_and_both_indexes_survive_backup(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKV,
        Provider::Redb
    )]
    provider: Provider,
) {
    compare_images(
        provider,
        startup,
        initial,
        |db| {
            for sql in [UPGRADE, EXACT, EXTRA, REMOVE, ANALYZE] {
                rows(db, sql);
            }
        },
        check,
        |provider, path| {
            assert!(provider
                .open(path, crate::series::startup().unwrap())
                .is_err());
        },
    );
}

#[test]
fn conversion_and_malformed_appends_are_atomic() {
    let db = startup().in_memory().unwrap();
    initial(&db);
    let before = check(&db);
    rows(&db, "BEGIN");
    rows(&db, EXACT);
    assert_eq!(rows(&db, READ)[0]["v"], Value::Str("43/2".into()));
    rows(&db, "ROLLBACK");
    assert_eq!(check(&db), before);
    rows(&db, EXACT);
    let converted = rows(&db, READ);
    fails(
        &db,
        r#"CALL uqa_data_model.apply('readings','append','[{"series_id":7,"timestamp_ns":103,"sequence":0,"value":"1/3"},{"series_id":7,"timestamp_ns":104,"sequence":0,"value":"1/0"}]')"#,
        "22012",
    );
    assert_eq!(converted, rows(&db, READ));
    rows(&db, EXTRA);
    rows(&db, REMOVE);
    check(&db);
}

#[test]
fn rational_key_order_matches_integer_products_and_validates_framing() {
    let control = ProductionControl::uncontrolled();
    let mut samples = Vec::new();
    for n in -24_i64..=24 {
        for d in 1_i64..=17 {
            let mut frame = Vec::new();
            rational::encode(&n.to_string(), &d.to_string(), &control, |part| {
                frame.extend_from_slice(part);
                Ok(())
            })
            .unwrap();
            let mut key = Vec::new();
            rational::order::encode(&frame, &control, |b| {
                key.push(b);
                Ok(())
            })
            .unwrap();
            rational::order::validate(&key).unwrap();
            for end in 0..key.len() {
                assert!(rational::order::validate(&key[..end]).is_err());
            }
            samples.push((n, d, key));
        }
    }
    for (a, b, left) in &samples {
        for (c, d, right) in &samples {
            assert_eq!(left.cmp(right), (a * d).cmp(&(c * b)), "{a}/{b} vs {c}/{d}");
        }
    }
}

#[test]
fn stored_bounds_and_prepared_literals_distinguish_adjacent_exact_values() {
    let db = startup().in_memory().unwrap();
    for statement in [
        "CREATE EXTENSION rational", CREATE, EXACT,
        r#"CALL uqa_data_model.apply('readings','append',
            '[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":"9007199254740992"},
              {"series_id":7,"timestamp_ns":101,"sequence":0,"value":"9007199254740993"},
              {"series_id":7,"timestamp_ns":102,"sequence":0,"value":"9007199254740994"}]')"#,
        "CREATE TABLE intervals(lo rational,hi rational)",
        "INSERT INTO intervals VALUES ('9007199254740993','9007199254740994')",
        "PREPARE samples(rational,rational) AS SELECT r.timestamp_ns FROM uqa_data_model.scan('readings','by_value',7,100,103,$1,$2) r",
    ] {
        rows(&db, statement);
    }
    let result = rows(&db, "SELECT r.timestamp_ns FROM intervals i CROSS JOIN LATERAL uqa_data_model.scan('readings','by_value',7,100,103,i.lo,i.hi) r");
    assert_eq!(result.len(), 1);
    assert_eq!(result[0]["timestamp_ns"], Value::Int(101));
    assert_eq!(
        result,
        rows(
            &db,
            "EXECUTE samples('9007199254740993','9007199254740994')"
        )
    );
    assert!(rows(&db, "EXECUTE samples('1/2','2/4')").is_empty());
}

#[test]
fn binary64_migration_preserves_extremes_and_negative_values() {
    let db = startup().in_memory().unwrap();
    for statement in [
        "CREATE EXTENSION rational",
        CREATE,
        r#"CALL uqa_data_model.apply('readings','append',
            '[{"series_id":7,"timestamp_ns":100,"sequence":0,"value":5e-324},
              {"series_id":7,"timestamp_ns":101,"sequence":0,"value":-1.25},
              {"series_id":7,"timestamp_ns":102,"sequence":0,"value":1.7976931348623157e308}]')"#,
        EXACT,
    ] {
        rows(&db, statement);
    }
    let result = rows(&db, READ);
    // The first positive subnormal is 1 / 2^1074. The last finite value
    // is (2^53 - 1) * 2^971. Both expectations use integer arithmetic.
    assert_eq!(result[0]["v"],Value::Str("1/202402253307310618352495346718917307049556649764142118356901358027430339567995346891960383701437124495187077864316811911389808737385793476867013399940738509921517424276566361364466907742093216341239767678472745068562007483424692698618103355649159556340810056512358769552333414615230502532186327508646006263307707741093494784".into()));
    assert_eq!(result[1]["v"], Value::Str("-5/4".into()));
    assert_eq!(result[2]["v"],Value::Str("179769313486231570814527423731704356798070567525844996598917476803157260780028538760589558632766878171540458953514382464234321326889464182768467546703537516986049910576551282076245490090389328944075868508455133942304583236903222948165808559332123348274797826204144723168738177180919299881250404026184124858368/1".into()));
    let tiny = rows(&db,"SELECT timestamp_ns FROM uqa_data_model.scan('readings','by_value',7,100,103,'0'::rational,'1'::rational)");
    assert_eq!(tiny.len(), 1);
    assert_eq!(tiny[0]["timestamp_ns"], Value::Int(100));
}
