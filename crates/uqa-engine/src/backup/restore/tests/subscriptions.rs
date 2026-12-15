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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_in_progress_and_ready_table_mappings(#[case] provider: Provider) {
    use crate::{
        tests::subscription_relations::{create_orders, orders},
        TableSyncProgress::{AppliedThrough, BeginCopy, FinishCopy, Synchronized},
    };
    use uqa_core::{LogSequenceNumber, Value};
    let observe = |db: &Engine| {
        db.sql(
            "SELECT s.subname, r.srsubid, r.srrelid, c.relname, r.srsubstate, r.srsublsn
             FROM pg_catalog.pg_subscription_rel r
             JOIN pg_subscription s ON s.oid=r.srsubid
             JOIN pg_class c ON c.oid=r.srrelid ORDER BY c.relname",
            &[],
        )
        .unwrap()
        .rows
    };
    let point = LogSequenceNumber(0x2_0000_0001);
    let applied = LogSequenceNumber(point.0 + 12);
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            create_orders(&db);
            let (subscription, table) = orders(&db);
            for event in [BeginCopy, FinishCopy, Synchronized(point)] {
                assert!(db
                    .advance_subscription_relation(subscription, table, event)
                    .unwrap());
            }
            db
        },
        |db| {
            let (subscription, table) = orders(db);
            db.sql(
                "ALTER SUBSCRIPTION shop SET PUBLICATION archive WITH (copy_data=false)",
                &[],
            )
            .unwrap();
            assert_eq!(orders(db), (subscription, table));
            assert!(db
                .advance_subscription_relation(subscription, table, AppliedThrough(applied))
                .unwrap());
        },
        observe,
    );
    assert_eq!((before.len(), after.len()), (2, 2));
    assert_eq!(before[0]["srrelid"], after[0]["srrelid"]);
    assert_eq!(before[0]["srsubstate"], Value::Str("s".into()));
    assert_eq!(before[0]["srsublsn"], Value::LogSequenceNumber(point));
    assert_eq!(after[0]["srsubstate"], Value::Str("r".into()));
    assert_eq!(after[0]["srsublsn"], Value::LogSequenceNumber(applied));
    assert_eq!(before[1]["relname"], Value::Str("prices".into()));
    assert_eq!(after[1]["relname"], Value::Str("orders_archive".into()));
    assert_eq!(after[1]["srsublsn"], Value::Null);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn subscription_reports_follow_restored_bindings_without_live_workers_or_counts(
    #[case] provider: Provider,
) {
    use crate::{
        tests::subscription_relations::{create_orders, orders},
        SubscriptionConflict, SubscriptionEvent, SubscriptionWorkerKind,
    };
    use std::sync::Arc;
    use uqa_core::Value;

    let source = std::cell::OnceCell::new();
    let (initial, changed) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            source.set(Arc::downgrade(&db.statistics)).unwrap();
            create_orders(&db);
            db.sql(
                "CREATE VIEW subscriber_activity AS
                   SELECT subid,subname,pid FROM pg_catalog.pg_stat_subscription;
                 CREATE VIEW subscriber_counts AS
                   SELECT subid,apply_error_count,confl_insert_exists FROM pg_catalog.pg_stat_subscription_stats;
                 CREATE ROLE audit_reader;
                 GRANT EXECUTE ON FUNCTION pg_stat_reset_subscription_stats(oid) TO audit_reader",
                &[],
            ).unwrap();
            let sub = orders(&db).0;
            db.start_subscription_worker(sub, SubscriptionWorkerKind::Apply)
                .unwrap()
                .report(SubscriptionEvent::ApplyError(Some(
                    SubscriptionConflict::InsertExists,
                )))
                .unwrap();
            db
        },
        |db| {
            db.sql("REVOKE EXECUTE ON FUNCTION pg_stat_reset_subscription_stats(oid) FROM audit_reader;
                ALTER SUBSCRIPTION shop RENAME TO outlet;
                ALTER SUBSCRIPTION outlet SET (disable_on_error=true)",&[]).unwrap();
            let sub = orders(db).0;
            db.start_subscription_worker(sub, SubscriptionWorkerKind::Apply)
                .unwrap()
                .report(SubscriptionEvent::ApplyError(None))
                .unwrap();
        },
        |db| {
            let original = source
                .get()
                .unwrap()
                .ptr_eq(&Arc::downgrade(&db.statistics));
            let row = db.sql(
                "SELECT a.subname, a.pid, s.subenabled, c.apply_error_count, c.confl_insert_exists,
                    has_function_privilege('audit_reader','pg_stat_reset_subscription_stats(oid)','EXECUTE') AS allowed
                 FROM subscriber_activity a JOIN subscriber_counts c ON a.subid=c.subid
                      JOIN pg_subscription s ON a.subid=s.oid",
                &[],
            ).unwrap().rows.remove(0);
            assert_eq!(row["pid"], Value::Null);
            let enabled = row["subenabled"] == Value::Bool(true);
            assert_eq!(row["confl_insert_exists"], Value::Int(i64::from(original)));
            assert_eq!(
                row["apply_error_count"],
                Value::Int(if original {
                    if enabled {
                        1
                    } else {
                        2
                    }
                } else {
                    0
                })
            );
            (
                row["subname"].clone(),
                row["subenabled"].clone(),
                row["allowed"].clone(),
            )
        },
    );
    assert_eq!(
        initial,
        (
            Value::Str("shop".into()),
            Value::Bool(true),
            Value::Bool(true)
        )
    );
    assert_eq!(
        changed,
        (
            Value::Str("outlet".into()),
            Value::Bool(false),
            Value::Bool(false)
        )
    );
}
