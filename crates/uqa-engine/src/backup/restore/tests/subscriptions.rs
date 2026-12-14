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
fn restores_subscription_rows_origins_privileges_and_references(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        [
            "SELECT * FROM pg_catalog.pg_subscription ORDER BY subname",
            "SELECT * FROM pg_catalog.pg_subscription WHERE subname='unchanged'",
            "SELECT s.subname,r.rolname,o.roident,o.roname FROM pg_subscription s JOIN pg_roles r ON r.oid=s.subowner JOIN pg_replication_origin o ON o.roname='pg_'||s.oid::text ORDER BY s.subname",
            "SELECT has_column_privilege('reader','pg_subscription','subconninfo','SELECT')",
            "SELECT * FROM receiver_names ORDER BY subname",
            "SELECT roident,roname FROM pg_replication_origin ORDER BY roident",
        ].map(|sql| db.sql(sql,&[]).unwrap().rows)
    };
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql("CREATE ROLE reader;
                CREATE SUBSCRIPTION unchanged CONNECTION 'dbname=reports' PUBLICATION metrics WITH(connect=false,slot_name=NONE);
                CREATE SUBSCRIPTION \"Mixed-Slot\" CONNECTION 'dbname=app' PUBLICATION inventory WITH(connect=false);
                ALTER SUBSCRIPTION \"Mixed-Slot\" RENAME TO previous;
                CREATE SUBSCRIPTION obsolete CONNECTION 'dbname=history' PUBLICATION prices WITH(connect=false,slot_name=NONE);
                CREATE VIEW receiver_names AS SELECT subname,subskiplsn,subpublications FROM pg_catalog.pg_subscription",&[]).unwrap();
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let state = observe(&db);
            drop(db);
            let reopened = provider.open(path);
            assert_eq!(state, observe(&reopened));
            reopened
        },
        |db| {
            db.sql("BEGIN;
                ALTER SUBSCRIPTION previous RENAME TO changed;
                ALTER SUBSCRIPTION changed CONNECTION 'dbname=changed';
                ALTER SUBSCRIPTION changed SKIP (lsn='FFFFFFFF/FFFFFFFF');
                ALTER SUBSCRIPTION changed ADD PUBLICATION prices, orders WITH(refresh=false);
                ALTER SUBSCRIPTION changed SET(binary=true,streaming=on,synchronous_commit='local');
                ALTER SUBSCRIPTION changed OWNER TO reader;
                GRANT SELECT(subconninfo) ON pg_catalog.pg_subscription TO reader;
                DROP SUBSCRIPTION obsolete;
                CREATE SUBSCRIPTION added CONNECTION 'dbname=mirror' PUBLICATION a,b WITH(connect=false,slot_name='mirror_slot');
                COMMIT",&[]).unwrap();
        },
        observe,
    );
    assert_eq!(before[0].len(), 3);
    assert_eq!(after[0].len(), 3);
    assert_eq!(after[2].len(), 3);
    assert_eq!(after[5].len(), 3);
    assert_eq!(before[1], after[1]);
    for i in [0, 2, 3, 4, 5] {
        assert_ne!(before[i], after[i]);
    }
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn peers_see_subscription_and_origin_at_the_same_commit(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("subscription_peers"));
    let peer = db.new_session().unwrap();
    let count = |session: &Engine| {
        [
            "SELECT count(*) FROM pg_subscription",
            "SELECT count(*) FROM pg_replication_origin",
        ]
        .map(|sql| session.sql(sql, &[]).unwrap().rows[0]["count"].clone())
    };
    let before = count(&peer);
    db.sql("BEGIN;CREATE SUBSCRIPTION local_feed CONNECTION 'dbname=inventory' PUBLICATION changes WITH (connect=false,slot_name=NONE)",&[]).unwrap();
    assert_eq!(before, count(&peer));
    let created = count(&db);
    assert_eq!(created, [uqa_core::Value::Int(1), uqa_core::Value::Int(1)]);
    db.sql("COMMIT", &[]).unwrap();
    assert_eq!(created, count(&peer));
    db.sql("BEGIN;DROP SUBSCRIPTION local_feed", &[]).unwrap();
    assert_eq!(created, count(&peer));
    db.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(created, count(&db));
    db.sql("DROP SUBSCRIPTION local_feed", &[]).unwrap();
    assert_eq!(before, count(&peer));
}
