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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn limited_ranges_bind_the_composite_key_after_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE parcels(code text, part text, payload text, PRIMARY KEY(code, part));
                 INSERT INTO parcels SELECT 'p' || g::text, s, repeat('x', 1000)
                   FROM generate_series(1001,1096) AS ids(g), (VALUES ('d'), ('s')) AS parts(s)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE parcels SET code='p1097' WHERE code='p1096' AND part='d';
                 DELETE FROM parcels WHERE code='p1095' AND part='s';
                 INSERT INTO parcels VALUES ('p1098','s','new');
                 ANALYZE parcels",
                &[],
            )
            .unwrap();
        },
        |db| {
            let read = |condition, bound| parcel_keys(db, condition, bound);
            let after = read("code > $1", "p1094");
            assert_eq!(after, read("$1 < code", "p1094"));
            let broad = read("parcels.code > $1", "p1001");
            assert_eq!(broad.len(), 9);
            assert!(broad.iter().all(|pair| pair.as_str() >= "p1002/"));
            assert_eq!(read("code > $1", "p9999"), [] as [String; 0]);
            let before = read("code <= $1", "p1002");
            assert_eq!(before, read("$1 >= code", "p1002"));
            let null = [crate::SQLParam::Scalar(Value::Null)];
            for predicate in [
                "code > $1",
                "$1 <= code",
                "code BETWEEN $1 AND 'z'",
                "code > $1 AND code <= 'z'",
                "NOT (code > $1)",
            ] {
                let query = format!("SELECT code FROM parcels WHERE {predicate} LIMIT 9");
                assert!(db.sql(&query, &null).unwrap().rows.is_empty(), "{query}");
            }
            let union = db
                .sql(
                    "SELECT code FROM parcels WHERE code > $1 OR code = 'p1002' LIMIT 9",
                    &null,
                )
                .unwrap();
            assert_eq!(union.rows.len(), 2);
            assert!(union
                .rows
                .iter()
                .all(|row| row["code"] == Value::Str("p1002".into())));
            (after, before)
        },
    );
    assert_eq!(initial.0, ["p1095/d", "p1095/s", "p1096/d", "p1096/s"]);
    assert_eq!(changed.0, ["p1095/d", "p1096/s", "p1097/d", "p1098/s"]);
    assert_eq!(initial.1, ["p1001/d", "p1001/s", "p1002/d", "p1002/s"]);
    assert_eq!(initial.1, changed.1);
}

fn parcel_keys(db: &Engine, condition: &str, bound: &str) -> Vec<String> {
    let params = [crate::SQLParam::Scalar(Value::Str(bound.into()))];
    let query = format!("SELECT code, part FROM parcels WHERE {condition} LIMIT 9");
    let plan = db
        .sql(
            &format!("EXPLAIN (ANALYZE, TIMING OFF, COSTS OFF, FORMAT JSON) {query}"),
            &params,
        )
        .unwrap();
    let Some(Value::Json(text)) = plan.value_at(0, 0) else {
        panic!("expected JSON plan for {query}")
    };
    let doc: serde_json::Value = serde_json::from_str(text).unwrap();
    let root = &doc[0]["Plan"];
    let scan = &root["Plans"][0];
    assert_eq!(root["Node Type"], "Limit", "{query}: {doc}");
    assert_eq!(scan["Node Type"], "Index Only Scan", "{query}: {doc}");
    assert_eq!(scan["Index Name"], "parcels_pkey", "{query}: {doc}");
    let reads = doc[0]["Node Executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["Node Type"] == "Relation Scan")
        .unwrap_or_else(|| panic!("missing scan for {query}: {doc}"));
    let projected = reads["Index-only Rows"].as_u64().unwrap();
    let fetched = reads["Heap Fetches"].as_u64().unwrap();
    let fields = crate::tests::held_fields(db, "parcels");
    let resident = ["code", "part"]
        .iter()
        .all(|key| fields.iter().any(|(name, _)| name == key));
    let mut rows: Vec<_> = db
        .sql(&query, &params)
        .unwrap()
        .rows
        .iter()
        .map(|row| {
            let (Value::Str(code), Value::Str(part)) = (&row["code"], &row["part"]) else {
                panic!("expected composite text key")
            };
            format!("{code}/{part}")
        })
        .collect();
    // The leading key can be available while the second key is cold.
    // In either case the scan must stop at the requested prefix.
    let count = u64::try_from(rows.len()).unwrap();
    let expected = if resident { (count, 0) } else { (0, count) };
    assert_eq!((projected, fetched), expected, "{query}: {fields:?} {doc}");
    rows.sort();
    assert!(rows.windows(2).all(|pair| pair[0] != pair[1]));
    rows
}
