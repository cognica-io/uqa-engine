//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{compare_full_and_incremental_restores, Engine, Provider, Value};

fn read(db: &Engine) -> [Vec<Value>; 7] {
    let queries = [
        "SELECT id FROM queue q WHERE q.owner='a' AND q.seq<=3 ORDER BY seq,id LIMIT 2",
        "SELECT id FROM queue WHERE 2<=seq AND 'a'=owner ORDER BY seq DESC,id LIMIT 2",
        "SELECT id FROM queue WHERE owner='a' AND seq BETWEEN 1 AND 2 ORDER BY seq,id",
        "SELECT count(*) FROM queue WHERE owner='a' AND seq<=3",
        "SELECT count(*) FROM queue WHERE state='open'",
        "SELECT id FROM queue WHERE state='open' ORDER BY seq,id LIMIT 1",
        "SELECT id FROM queue WHERE state='open' LIMIT 1",
    ];
    let run = || {
        queries.map(|query| {
            let result = db.sql(query, &[]).unwrap();
            (0..result.rows.len())
                .map(|i| result.value_at(i, 0).unwrap().clone())
                .collect::<Vec<_>>()
        })
    };
    let results = run();
    // Retaining even a single identity would exceed this session's limit.
    // Both ordered and reordered snapshots must remain readable.
    db.set_query_memory_limit(Some(1));
    let spilled = run();
    db.set_query_memory_limit(None);
    assert_eq!(spilled, results);
    results
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn prefix_and_unindexed_filters_follow_the_restored_snapshot(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE queue(id text PRIMARY KEY, owner text NOT NULL, seq bigint, state text NOT NULL, body text NOT NULL) WITH (autovacuum_enabled=false);
                 CREATE INDEX by_owner ON queue(owner,seq,id);
                 INSERT INTO queue SELECT 'z'||i, 'other', i, 'done', repeat('x',2000) FROM generate_series(1,128) g(i);
                 INSERT INTO queue VALUES ('d','a',3,'done','old'),('b','a',2,'done','second'),('a','a',2,'done','first'),('c','a',1,'done','stable'),('e','a',NULL,'done','empty');
                 ANALYZE queue;",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "DELETE FROM queue WHERE id='c';
                 UPDATE queue SET seq=1, state='open' WHERE id='d';
                 UPDATE queue SET owner='other' WHERE id='b';
                 INSERT INTO queue VALUES ('f','a',2,'open','new');
                 ANALYZE queue;",
                &[],
            )
            .unwrap();
        },
        read,
    );
    // PostgreSQL 18.4 with duplicate sort keys, a NULL range value and an empty queue.
    let id = |s: &str| Value::Str(s.to_owned());
    assert_eq!(
        initial,
        [
            vec![id("c"), id("a")],
            vec![id("d"), id("a")],
            vec![id("c"), id("a"), id("b")],
            vec![Value::Int(4)],
            vec![Value::Int(0)],
            vec![],
            vec![],
        ]
    );
    assert_eq!(
        changed,
        [
            vec![id("d"), id("a")],
            vec![id("a"), id("f")],
            vec![id("d"), id("a"), id("f")],
            vec![Value::Int(3)],
            vec![Value::Int(2)],
            vec![id("d")],
            vec![id("d")],
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn wide_field_projections_follow_the_restored_version(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE documents(id int PRIMARY KEY, state text NOT NULL, body text NOT NULL) WITH (autovacuum_enabled=false);
                 INSERT INTO documents VALUES (1,'done',repeat('x',2000)), (2,'open',repeat('β',10000)), (3,'open',repeat('c',4000))",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "BEGIN; UPDATE documents SET state='rolled back'; ROLLBACK;
                 UPDATE documents SET state='open',body=repeat('한',9000) WHERE id=1;
                 DELETE FROM documents WHERE id=2;
                 INSERT INTO documents VALUES (4,'done',repeat('δ',2048))",
                &[],
            )
            .unwrap();
        },
        |db| {
            let queries = [
                "SELECT id FROM documents WHERE state='open' ORDER BY id",
                "SELECT body FROM documents ORDER BY id",
            ];
            queries.map(|query| {
                let result = db.sql(query, &[]).unwrap();
                (0..result.rows.len())
                    .map(|i| result.value_at(i, 0).unwrap().clone())
                    .collect::<Vec<_>>()
            })
        },
    );
    let text = |s: &str, n| Value::Str(s.repeat(n));
    assert_eq!(
        initial,
        [
            vec![Value::Int(2), Value::Int(3)],
            vec![text("x", 2000), text("β", 10000), text("c", 4000)]
        ]
    );
    assert_eq!(
        changed,
        [
            vec![Value::Int(1), Value::Int(3)],
            vec![text("한", 9000), text("c", 4000), text("δ", 2048)]
        ]
    );
}
