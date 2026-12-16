//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{
    compare_live_and_restored, execute, fails, open, scans::PERMIT_READ, Provider, APPLY, CREATE,
    DROP, UPGRADE,
};
use uqa_core::Value;

const ANALYZE: &str = r#"CALL uqa_data_model.analyze_instance('"Live:sample.v1"')"#;
const REPORT: &str = "SELECT * FROM uqa_data_model.statistics()";
const RENAME: &str = r#"CALL uqa_data_model.rename_instance('"Live:sample.v1"','renamed')"#;

#[test]
fn statistics_require_ownership_and_remain_stable_until_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &dir.path().join("db"));
    execute(&db, CREATE);
    execute(&db, "CREATE ROLE reader");
    execute(&db, PERMIT_READ);
    execute(&db, "SET ROLE reader");
    fails(&db, ANALYZE, "42501");
    execute(&db, "RESET ROLE");
    assert!(execute(&db, REPORT).is_empty());
    execute(&db, ANALYZE);
    let initial = execute(&db, REPORT);
    assert_eq!(initial.len(), 1);
    assert_eq!(
        initial[0]["instance_oid"],
        Value::Int(i64::from(super::instance(&db).oid.get()))
    );
    assert_eq!(initial[0]["section_id"], Value::Int(1));
    assert_eq!(initial[0]["record_count"], Value::Int(1));
    assert_eq!(initial[0]["key_bytes"], Value::Int(4));
    assert_eq!(initial[0]["value_bytes"], Value::Int(5));
    execute(&db, APPLY);
    assert_eq!(execute(&db, REPORT), initial);
    execute(&db, "BEGIN; SAVEPOINT measured");
    execute(&db, ANALYZE);
    let refreshed = execute(&db, REPORT);
    assert_ne!(
        initial[0]["statistics_generation"],
        refreshed[0]["statistics_generation"]
    );
    assert_eq!(refreshed[0]["record_count"], Value::Int(2));
    assert_eq!(refreshed[0]["key_bytes"], Value::Int(8));
    assert_eq!(refreshed[0]["value_bytes"], Value::Int(13));
    execute(&db, "ROLLBACK TO measured; COMMIT");
    assert_eq!(execute(&db, REPORT), initial);
    execute(&db, RENAME);
    assert_eq!(execute(&db, REPORT), initial);
    execute(&db, CREATE);
    execute(&db, ANALYZE);
    assert_eq!(execute(&db, REPORT).len(), 2);
    execute(&db, DROP);
    assert_eq!(execute(&db, REPORT), initial);
}

#[derive(Debug, Clone, Copy)]
enum Change {
    DataOnly,
    First,
    Refresh,
    Upgrade,
    Remove,
}

#[rstest::rstest]
fn statistics_backup(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(
        Change::DataOnly,
        Change::First,
        Change::Refresh,
        Change::Upgrade,
        Change::Remove
    )]
    change: Change,
) {
    let ((before, old_data), (after, new_data)) = compare_live_and_restored(
        provider,
        |path| {
            let db = open(provider, path);
            execute(&db, CREATE);
            execute(
                &db,
                "CREATE VIEW sizes AS SELECT * FROM uqa_data_model.statistics()",
            );
            if !matches!(change, Change::First) {
                execute(&db, ANALYZE);
            }
            (db, ())
        },
        |db| {
            execute(db, APPLY);
            execute(
                db,
                match change {
                    Change::DataOnly => return,
                    Change::First | Change::Refresh => ANALYZE,
                    Change::Upgrade => UPGRADE,
                    Change::Remove => DROP,
                },
            );
        },
        |db, _| {
            let rows = execute(db, REPORT);
            if matches!(change, Change::DataOnly) {
                let data = execute(db, super::scans::SCAN);
                return (rows, data);
            }

            assert_eq!(rows, execute(db, "SELECT * FROM sizes"));
            (rows, Vec::new())
        },
    );
    if matches!(change, Change::First) {
        assert!(before.is_empty());
    } else {
        assert_eq!(before[0]["record_count"], Value::Int(1));
    }
    match change {
        Change::DataOnly => {
            assert_eq!(before, after);
            assert_ne!(old_data, new_data);
        }
        Change::First | Change::Refresh => {
            assert_eq!(after[0]["record_count"], Value::Int(2));
            assert_eq!(after[0]["value_bytes"], Value::Int(13));
        }
        Change::Upgrade | Change::Remove => assert!(after.is_empty()),
    }
}

#[test]
fn routine_bodies_use_the_selected_model_signature() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(Provider::Memory, &dir.path().join("db"));
    for invalid in [
        "analyze_instance()",
        "analyze_instance(1)",
        "analyze_instance('x',false)",
        "analyze_instance(name => 'x')",
        "apply('a','b',TRUE)",
    ] {
        fails(
            &db,
            &format!("CREATE PROCEDURE bad() LANGUAGE SQL AS $$ CALL uqa_data_model.{invalid} $$"),
            "42883",
        );
    }
    execute(&db, CREATE);
    execute(&db,"CREATE PROCEDURE measure(label text) LANGUAGE SQL AS $$ CALL uqa_data_model.analyze_instance(label) $$");
    execute(&db, r#"CALL measure('"Live:sample.v1"')"#);
    assert_eq!(
        execute(&db, "SELECT * FROM uqa_data_model.statistics()").len(),
        1
    );
}
