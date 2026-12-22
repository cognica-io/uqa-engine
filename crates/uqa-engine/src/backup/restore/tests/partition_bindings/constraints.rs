//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn partition_constraint_origins_survive_detach_and_replacement(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE targets (n int PRIMARY KEY);
                 INSERT INTO targets VALUES (2);
                 CREATE TABLE root (id int NOT NULL, n int REFERENCES targets(n)) PARTITION BY RANGE (id);
                 CREATE TABLE prior PARTITION OF root FOR VALUES FROM (1) TO (10);
                 CREATE TABLE copied PARTITION OF root FOR VALUES FROM (10) TO (20);
                 ALTER TABLE prior ADD CONSTRAINT local_u UNIQUE(id);
                 ALTER TABLE root ADD CONSTRAINT root_pk PRIMARY KEY (id);
                 INSERT INTO root VALUES (3,2), (12,2)",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "ALTER TABLE root DETACH PARTITION copied;
                 ALTER TABLE root RENAME CONSTRAINT root_pk TO renamed;
                 CREATE TABLE fresh PARTITION OF root FOR VALUES FROM (10) TO (20);
                 INSERT INTO root VALUES (14,2);
                 DELETE FROM copied WHERE id=12",
                &[],
            )
            .unwrap();
        },
        |db| {
            let constraints = db.sql(
                "SELECT r.relname::text AS rel, c.conname::text AS cname, c.contype::text AS kind,
                        c.conislocal AS own, c.coninhcount AS copies, c.connoinherit AS noinherit,
                        p.conname::text AS attached, i.relname::text AS idx
                 FROM pg_constraint c JOIN pg_class r ON r.oid=c.conrelid
                 LEFT JOIN pg_constraint p ON p.oid=c.conparentid
                 LEFT JOIN pg_class i ON i.oid=c.conindid
                 WHERE r.relname IN ('root','prior','copied','fresh') AND c.contype IN ('p','u','f')
                 ORDER BY 1,2", &[],
            ).unwrap().rows;
            let rows = db
                .sql(
                    "SELECT id,n FROM root UNION ALL SELECT id,n FROM ONLY copied ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            (constraints, rows)
        },
    );
    assert_eq!(before.0.len(), 6);
    assert_eq!(after.0.len(), 8);
    assert_ne!(before.1, after.1);
    for (rows, parent) in [(&before.0, "root_pk"), (&after.0, "renamed")] {
        let retained = rows
            .iter()
            .find(|row| row["cname"] == Value::Str("local_u".into()))
            .unwrap();
        assert_eq!(retained["kind"], Value::Str("u".into()));
        assert_eq!(retained["attached"], Value::Str(parent.into()));
        assert_eq!(retained["noinherit"], Value::Bool(true));
    }
    for detached in after
        .0
        .iter()
        .filter(|row| row["rel"] == Value::Str("copied".into()))
    {
        assert_eq!(detached["own"], Value::Bool(true));
        assert_eq!(detached["noinherit"], Value::Bool(false));
        assert_eq!(detached["attached"], Value::Null);
    }
}
