//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;

pub(super) fn scan(db: &Engine, query: &str) -> Vec<String> {
    db.sql(&format!("EXPLAIN (COSTS OFF) {query}"), &[])
        .unwrap()
        .rows
        .into_iter()
        .map(|row| {
            let Value::Str(line) = &row["QUERY PLAN"] else {
                panic!("TEXT result")
            };
            line.clone()
        })
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn explain_access_follows_restored_index_identities(
    #[case] provider: Provider,
    #[values(3, 480)] population: i32,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(&format!("CREATE TABLE cargo(id integer PRIMARY KEY, code text, destination text);
                    INSERT INTO cargo SELECT i, 'c-' || i, 'd-' || i FROM generate_series(1,{population}) AS g(i);
                    CREATE INDEX old_code ON cargo(code);
                    ANALYZE cargo"), &[]).unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX old_code;
                    UPDATE cargo SET code='redirected' WHERE id=1;
                    DELETE FROM cargo WHERE id=2;
                    INSERT INTO cargo VALUES(1001,'c-1001','d-1001');
                    CREATE INDEX \"New.destination\" ON cargo(destination);
                    ANALYZE cargo",
                &[],
            )
            .unwrap();
        },
        |db| {
            [
                scan(db, "SELECT id FROM cargo WHERE id=3"),
                scan(db, "SELECT code FROM cargo WHERE code='c-3'"),
                scan(db, "SELECT destination FROM cargo WHERE destination='d-3'"),
            ]
        },
    );
    assert_eq!(initial[0], changed[0]);
    if population == 3 {
        for plan in initial.iter().chain(&changed) {
            assert_eq!(plan[0], "Seq Scan on cargo");
        }
        return;
    }
    assert_eq!(initial[0][0], "Index Only Scan using cargo_pkey on cargo");
    assert_eq!(initial[1][0], "Index Only Scan using old_code on cargo");
    assert_eq!(changed[1][0], "Seq Scan on cargo");
    assert_eq!(initial[2][0], "Seq Scan on cargo");
    assert_eq!(
        changed[2][0],
        "Index Only Scan using \"New.destination\" on cargo"
    );
}
