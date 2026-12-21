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
fn explain_access_follows_restored_index_identities(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE cargo(id integer PRIMARY KEY, code text, destination text);
                    INSERT INTO cargo VALUES (1, 'c-1', 'd-1'), (2, 'c-2', 'd-2'), (3, 'c-3', 'd-3');
                    CREATE INDEX old_code ON cargo(code);
                    ANALYZE cargo", &[]).unwrap();
        },
        |db| {
            db.sql(
                "DROP INDEX old_code;
                    UPDATE cargo SET code='redirected' WHERE id=1;
                    DELETE FROM cargo WHERE id=2;
                    INSERT INTO cargo VALUES(4,'c-4','d-4');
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
    assert_eq!(initial[0][0], "Index Only Scan using cargo_pkey on cargo");
    assert_eq!(initial[1][0], "Index Only Scan using old_code on cargo");
    assert_eq!(changed[1][0], "Seq Scan on cargo");
    assert_eq!(initial[2][0], "Seq Scan on cargo");
    assert_eq!(
        changed[2][0],
        "Index Only Scan using \"New.destination\" on cargo"
    );
}
