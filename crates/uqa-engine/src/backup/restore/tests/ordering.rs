//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{providers::compare_full_and_incremental_restores, Engine, Value};
use crate::tests::providers::Provider;

const QUERIES: [&str; 17] = [
    "SELECT total FROM (SELECT score, sum(id) AS total FROM ordering_input GROUP BY ROLLUP(score)) AS r ORDER BY total",
    "SELECT score AS k FROM ordering_input ORDER BY 1 DESC NULLS LAST, k ASC NULLS FIRST FETCH FIRST 2 ROWS WITH TIES",
    "SELECT DISTINCT score AS k FROM ordering_input ORDER BY 1 DESC NULLS LAST FETCH FIRST 2 ROWS WITH TIES",
    "SELECT id FROM ordering_input ORDER BY score DESC NULLS LAST, id OFFSET 1 LIMIT 2",
    "SELECT id FROM (SELECT id FROM ordering_input ORDER BY COALESCE(score, -1) DESC FETCH FIRST 2 ROWS WITH TIES) AS s ORDER BY id",
    "SELECT v FROM (SELECT id, generate_series(1, id % 2 + 1) AS v FROM ordering_input ORDER BY COALESCE(score, -1) DESC, id FETCH FIRST 3 ROWS ONLY) AS s ORDER BY id, v",
    "SELECT id FROM (SELECT id, row_number() OVER (ORDER BY id) AS rn FROM ordering_input ORDER BY COALESCE(score, -1) DESC, rn LIMIT 3) AS s ORDER BY id",
    "SELECT DISTINCT ON (score) id FROM ordering_input ORDER BY score DESC NULLS LAST, id DESC LIMIT 2",
    "SELECT count(*) AS n FROM ordering_input GROUP BY score ORDER BY max(id) DESC FETCH FIRST 2 ROWS ONLY",
    "SELECT picked FROM (SELECT DISTINCT ON (count(*)) max(id) AS picked FROM ordering_input GROUP BY score ORDER BY count(*), max(id) DESC) AS s ORDER BY picked",
    "SELECT score_key FROM (SELECT COALESCE(score, -1) AS score_key FROM ordering_input GROUP BY GROUPING SETS ((score), ()) ORDER BY count(*) DESC, COALESCE(score, -1) DESC FETCH FIRST 2 ROWS WITH TIES) AS s ORDER BY score_key",
    "SELECT id FROM (SELECT ordering_input.* FROM ordering_input WHERE score IS NOT NULL ORDER BY score DESC, id FETCH FIRST 2 ROWS ONLY) AS s ORDER BY id",
    "SELECT k FROM (SELECT min(id) AS k FROM ordering_input GROUP BY score HAVING count(*) >= 1 ORDER BY (SELECT max(id) FROM ordering_input) DESC, min(id) DESC LIMIT 2) AS s ORDER BY k",
    "SELECT nested*100+sibling AS pair FROM (SELECT id,generate_series(1,generate_series(1,id%2+1)) AS nested,generate_series(10,11) AS sibling FROM ordering_input WHERE id IN (1,6)) AS s ORDER BY id,nested,sibling",
    "SELECT id FROM (SELECT score::bigint AS id FROM ordering_input INTERSECT ALL SELECT val::smallint FROM (VALUES (2),(2),(3),(4),(4)) AS v(val)) AS s ORDER BY id",
    "SELECT picked FROM (SELECT COALESCE(score, -1) AS bucket, min(id) AS picked FROM ordering_input GROUP BY bucket ORDER BY bucket DESC FETCH FIRST 2 ROWS WITH TIES) AS g ORDER BY picked",
    "SELECT count(*) AS expanded FROM ordering_input GROUP BY generate_series(1, score) ORDER BY generate_series(1, score)",
];

fn cursor_rows(db: &Engine) -> Vec<(Value, Value)> {
    let cursor = db.sql_cursor("SELECT id AS pick, score AS pick FROM ordering_input WHERE score > 1 OR score IS NULL ORDER BY id", &[]).unwrap();
    assert_eq!(cursor.columns(), ["pick", "pick"]);
    let count = cursor.row_count();
    let mut rows = Vec::new();
    for batch in cursor {
        let batch = batch.unwrap();
        let columns = batch.columns();
        rows.extend(
            columns[0]
                .values
                .iter()
                .cloned()
                .zip(columns[1].values.iter().cloned()),
        );
    }
    assert_eq!(rows.len(), count);
    rows
}

fn ordered_rows(db: &Engine) -> Vec<Vec<i64>> {
    QUERIES
        .iter()
        .map(|sql| {
            let direct = db.sql(sql, &[]).unwrap();
            let statement = db.prepare_statement(sql, &[]).unwrap();
            let prepared = db.execute_prepared_statement(&statement, &[]).unwrap();
            assert_eq!(prepared.rows, direct.rows, "{sql}");
            db.finalize_prepared_statement(&statement);
            let explain = db
                .sql(
                    &format!("EXPLAIN (ANALYZE, MEMORY, FORMAT JSON) {sql}"),
                    &[],
                )
                .unwrap();
            let Some(Value::Json(output) | Value::Str(output)) = explain.value_at(0, 0) else {
                panic!("missing JSON plan for {sql}")
            };
            let document: serde_json::Value = serde_json::from_str(output).unwrap();
            let planning = &document[0]["Planning"];
            assert!(
                planning["Memory Allocated"].as_u64().unwrap()
                    >= planning["Memory Used"].as_u64().unwrap()
            );
            (0..direct.rows.len())
                .map(|row| match direct.value_at(row, 0) {
                    Some(Value::Int(value)) => *value,
                    other => panic!("unexpected ordered value {other:?} for {sql}"),
                })
                .collect()
        })
        .collect()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn ordered_limit_and_ties_follow_the_restored_snapshot(#[case] provider: Provider) {
    let ((initial, before), (changed, after)) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE ordering_input(id integer PRIMARY KEY, score integer); INSERT INTO ordering_input VALUES (1,3),(2,2),(3,2),(4,1),(5,NULL)", &[]).unwrap();
        },
        |db| {
            db.sql("DELETE FROM ordering_input WHERE id=1; UPDATE ordering_input SET score=4 WHERE id=4; INSERT INTO ordering_input VALUES(6,4)", &[]).unwrap();
        },
        |db| (ordered_rows(db), cursor_rows(db)),
    );
    // Each result was captured from PostgreSQL 18.4 at both snapshots.
    let pair = |id, score| (Value::Int(id), Value::Int(score));
    assert_eq!(
        before,
        [
            pair(1, 3),
            pair(2, 2),
            pair(3, 2),
            (Value::Int(5), Value::Null)
        ]
    );
    assert_eq!(
        after,
        [
            pair(2, 2),
            pair(3, 2),
            pair(4, 4),
            (Value::Int(5), Value::Null),
            pair(6, 4)
        ]
    );
    assert_eq!(
        initial,
        [
            vec![1, 4, 5, 5, 15],
            vec![3, 2, 2],
            vec![3, 2],
            vec![2, 3],
            vec![1, 2, 3],
            vec![1, 2, 1],
            vec![1, 2, 3],
            vec![1, 3],
            vec![1, 1],
            vec![3, 5],
            vec![-1, 2],
            vec![1, 2],
            vec![4, 5],
            vec![110, 111, 211],
            vec![2, 2, 3],
            vec![1, 2],
            vec![4, 3, 1],
        ]
    );
    assert_eq!(
        changed,
        [
            vec![5, 5, 10, 20],
            vec![4, 4],
            vec![4, 2],
            vec![6, 2],
            vec![4, 6],
            vec![1, 1, 1],
            vec![2, 4, 6],
            vec![6, 3],
            vec![2, 1],
            vec![5, 6],
            vec![-1, 4],
            vec![4, 6],
            vec![4, 5],
            vec![110],
            vec![2, 2, 4, 4],
            vec![2, 4],
            vec![4, 4, 2, 2],
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn grouped_text_pairs_follow_the_restored_rows(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE shipped(id integer PRIMARY KEY, flag text, status text, quantity integer, day integer);
                    INSERT INTO shipped VALUES(1,'A','O',5,1),(2,'A','O',8,2),(3,NULL,'O',7,3),(4,'','O',0,1),(5,'완','료',10,1),(6,'long','O',12,4),(7,'A','O',80,6)", &[]).unwrap();
        },
        |db| {
            db.sql("UPDATE shipped SET status='R',quantity=9 WHERE id=1;
                    DELETE FROM shipped WHERE id=4;
                    INSERT INTO shipped VALUES(8,'완','료',4,2),(9,'long','O',3,4),(10,'O','A',11,1)", &[]).unwrap();
        },
        |db| {
            db.sql("SELECT flag,status,count(*) AS orders,sum(quantity) AS units FROM shipped WHERE day <= 4 GROUP BY flag,status ORDER BY flag,status", &[]).unwrap()
                .rows.into_iter().map(|row| {
                    ["flag", "status", "orders", "units"].map(|name| row[name].clone())
                }).collect::<Vec<_>>()
        },
    );
    let group = |flag: Option<&str>, status: &str, count, units| {
        [
            flag.map_or(Value::Null, |s| Value::Str(s.into())),
            Value::Str(status.into()),
            Value::Int(count),
            Value::Int(units),
        ]
    };
    assert_eq!(
        initial,
        [
            group(Some(""), "O", 1, 0),
            group(Some("A"), "O", 2, 13),
            group(Some("long"), "O", 1, 12),
            group(Some("완"), "료", 1, 10),
            group(None, "O", 1, 7),
        ]
    );
    assert_eq!(
        changed,
        [
            group(Some("A"), "O", 1, 8),
            group(Some("A"), "R", 1, 9),
            group(Some("O"), "A", 1, 11),
            group(Some("long"), "O", 2, 15),
            group(Some("완"), "료", 2, 14),
            group(None, "O", 1, 7),
        ]
    );
}
