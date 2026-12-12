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
        [
            "SELECT oid,pubname,pubowner,puballtables,pubinsert,pubupdate,pubdelete,pubtruncate,pubviaroot,pubgencols FROM pg_catalog.pg_publication ORDER BY pubname",
            "SELECT oid,prpubid,prrelid,prattrs,pg_get_expr(prqual,prrelid) FROM pg_catalog.pg_publication_rel ORDER BY oid",
            "SELECT oid,pnpubid,pnnspid FROM pg_catalog.pg_publication_namespace ORDER BY oid",
            "SELECT * FROM pg_catalog.pg_publication_tables ORDER BY pubname,schemaname,tablename",
            "SELECT * FROM inventory.items ORDER BY id"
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
    assert_eq!(before[3].len(), 3);
    assert_eq!(after[3].len(), 4);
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
