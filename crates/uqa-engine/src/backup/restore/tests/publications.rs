//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_source_restores;
use crate::{tests::providers::Provider, Engine};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn publications_keep_members_filters_and_ownership(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        let filters = db.sql("SELECT rowfilter FROM pg_catalog.pg_publication_tables WHERE pubname='rounding_changes'", &[]).unwrap();
        let uqa_core::Value::Str(predicate) = &filters.rows[0]["rowfilter"] else {
            panic!("publication is missing its expanded generation expression")
        };
        let selected = format!("SELECT id,whole FROM rounding WHERE {predicate} ORDER BY id");
        [
            "SELECT oid,pubname,pubowner,puballtables,pubinsert,pubupdate,pubdelete,pubtruncate,pubviaroot,pubgencols FROM pg_catalog.pg_publication ORDER BY pubname",
            "SELECT oid,prpubid,prrelid,prattrs,pg_get_expr(prqual,prrelid) FROM pg_catalog.pg_publication_rel ORDER BY oid",
            "SELECT oid,pnpubid,pnnspid FROM pg_catalog.pg_publication_namespace ORDER BY oid",
            "SELECT * FROM pg_catalog.pg_publication_tables ORDER BY pubname,schemaname,tablename",
            "SELECT * FROM inventory.items ORDER BY id",
            &selected
        ]
        .map(|sql| db.sql(sql, &[]).unwrap().rows)
    };
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql("CREATE SCHEMA inventory;
            CREATE ROLE publisher;
            CREATE TABLE inventory.items(id int PRIMARY KEY, qty int);
            INSERT INTO inventory.items VALUES (1,3);
            CREATE TABLE rounding(id int PRIMARY KEY, n numeric, whole integer GENERATED ALWAYS AS(n) VIRTUAL);
            INSERT INTO rounding VALUES (1, 1.4), (2, 1.6);
            CREATE PUBLICATION rounding_changes FOR TABLE rounding WHERE (whole=1) WITH (publish='insert');
            CREATE PUBLICATION stable FOR TABLES IN SCHEMA inventory;
            CREATE PUBLICATION removed FOR ALL TABLES;
            CREATE PUBLICATION changing FOR TABLE inventory.items(id,qty) WHERE (qty>1) WITH (publish='insert')",&[]).unwrap();
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let expected = observe(&db);
            drop(db);
            let db = provider.open(path);
            assert_eq!(observe(&db), expected);
            db
        },
        |db| {
            let expected = observe(db);
            db.sql(
                "BEGIN; DROP PUBLICATION stable;
                 ALTER PUBLICATION changing SET (publish='delete'); ROLLBACK",
                &[],
            )
            .unwrap();
            assert_eq!(observe(db), expected);
            db.sql(
                "DROP PUBLICATION removed;
            ALTER PUBLICATION rounding_changes SET TABLE rounding WHERE (whole=2);
            ALTER TABLE inventory.items RENAME COLUMN qty TO amount;
            ALTER PUBLICATION changing RENAME TO changed;
            ALTER PUBLICATION changed OWNER TO publisher;
            CREATE TABLE inventory.history (id int PRIMARY KEY);
            CREATE PUBLICATION added FOR TABLE inventory.history;
            UPDATE inventory.items SET amount=5",
                &[],
            )
            .unwrap();
        },
        observe,
    );
    assert_ne!(before, after);
    assert_eq!(before[2], after[2]);
    for (snapshot, selected, members) in [
        (
            &before,
            1,
            [
                ["changing", "inventory", "items"],
                ["removed", "inventory", "items"],
                ["removed", "public", "rounding"],
                ["rounding_changes", "public", "rounding"],
                ["stable", "inventory", "items"],
            ],
        ),
        (
            &after,
            2,
            [
                ["added", "inventory", "history"],
                ["changed", "inventory", "items"],
                ["rounding_changes", "public", "rounding"],
                ["stable", "inventory", "history"],
                ["stable", "inventory", "items"],
            ],
        ),
    ] {
        assert_eq!(snapshot[3].len(), members.len());
        for (row, expected) in snapshot[3].iter().zip(members) {
            assert_eq!(
                ["pubname", "schemaname", "tablename"].map(|key| row[key].clone()),
                expected.map(|name| uqa_core::Value::Str(name.into()))
            );
        }
        assert_eq!(snapshot[5].len(), 1);
        assert_eq!(snapshot[5][0]["id"], uqa_core::Value::Int(selected));
        assert_eq!(snapshot[5][0]["whole"], uqa_core::Value::Int(selected));
    }
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn publication_membership_reaches_other_sessions_on_commit(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("publication_peer"));
    db.sql(
        "CREATE TABLE published_items(id integer);CREATE PUBLICATION inventory",
        &[],
    )
    .unwrap();
    let peer = db.new_session().unwrap();
    let observe = |db: &Engine| {
        db.sql(
            "SELECT tablename FROM pg_publication_tables WHERE pubname='inventory'",
            &[],
        )
        .unwrap()
        .rows
        .len()
    };
    db.sql(
        "BEGIN;ALTER PUBLICATION inventory ADD TABLE published_items",
        &[],
    )
    .unwrap();
    assert_eq!(observe(&db), 1);
    assert_eq!(observe(&peer), 0);
    db.sql("COMMIT", &[]).unwrap();
    assert_eq!(observe(&peer), 1);
    peer.sql("BEGIN;DROP PUBLICATION inventory;ROLLBACK", &[])
        .unwrap();
    assert_eq!(observe(&db), 1);
    peer.sql("DROP PUBLICATION inventory", &[]).unwrap();
    assert_eq!(observe(&db), 0);
}
