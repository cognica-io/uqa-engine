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
fn preserves_names_identifiers_and_reused_numbers(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        [
            "SELECT roident, roname FROM pg_replication_origin ORDER BY roident",
            "SELECT pg_replication_origin_oid(''), pg_replication_origin_oid('stable')",
            "SELECT pg_replication_origin_oid('drop'), pg_replication_origin_oid('changed')",
        ]
        .map(|sql| db.sql(sql, &[]).unwrap().rows)
    };
    let (before, after) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "SELECT pg_replication_origin_create('');
                 SELECT pg_replication_origin_create('drop');
                 SELECT pg_replication_origin_create('stable');
                 SELECT pg_replication_origin_create('changed')",
                &[],
            )
            .unwrap();
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let initial = observe(&db);
            drop(db);
            let reopened = provider.open(path);
            assert_eq!(initial, observe(&reopened));
            reopened
        },
        |db| {
            db.sql(
                "SELECT pg_replication_origin_drop('drop');
                 SELECT pg_replication_origin_drop('changed');
                 SELECT pg_replication_origin_create('changed');
                 SELECT pg_replication_origin_create(repeat('é',256))",
                &[],
            )
            .unwrap();
        },
        observe,
    );
    assert_ne!(before[0], after[0]);
    assert_eq!(before[1], after[1]);
    assert_ne!(before[2], after[2]);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn committed_origins_reach_other_sessions(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("origin_peer"));
    let peer = db.new_session().unwrap();
    let count = |db: &Engine| {
        db.sql("SELECT roname FROM pg_replication_origin WHERE roident = pg_replication_origin_oid('source')", &[]).unwrap().rows.len()
    };
    db.sql("BEGIN; SELECT pg_replication_origin_create('source')", &[])
        .unwrap();
    assert_eq!(count(&db), 1);
    assert_eq!(count(&peer), 0);
    db.sql("COMMIT", &[]).unwrap();
    assert_eq!(count(&peer), 1);
    peer.sql(
        "BEGIN; SELECT pg_replication_origin_drop('source'); ROLLBACK",
        &[],
    )
    .unwrap();
    assert_eq!(count(&db), 1);
    peer.sql("SELECT pg_replication_origin_drop('source')", &[])
        .unwrap();
    assert_eq!(count(&db), 0);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_committed_progress_and_reused_slots(#[case] provider: Provider) {
    let (before, after) = super::providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE replicated (n int);
                 SELECT pg_replication_origin_create('orders');
                 SELECT pg_replication_origin_create('retired');
                 SELECT pg_replication_origin_create('stable');
                 SELECT pg_replication_origin_advance('retired', '1/10');
                 SELECT pg_replication_origin_advance('stable', '2/20');
                 SELECT pg_replication_origin_session_setup('orders');
                 SELECT pg_replication_origin_xact_setup('3/30', '2026-01-01 00:00:00+00');
                 INSERT INTO replicated VALUES (1)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "BEGIN;
                    SELECT pg_replication_origin_xact_setup('4/40', '2026-01-02 00:00:00+00');
                    INSERT INTO replicated VALUES (2);
                 COMMIT;
                    SELECT pg_replication_origin_session_reset();
                    SELECT pg_replication_origin_drop('retired');
                    SELECT pg_replication_origin_create('replacement');
                    SELECT pg_replication_origin_advance('replacement', '5/50');
                    SELECT pg_replication_origin_session_setup('orders')",
                &[],
            )
            .unwrap();
        },
        |db| {
            [
                "SELECT local_id,external_id,remote_lsn,local_lsn FROM pg_replication_origin_status ORDER BY local_id",
                "SELECT remote_lsn,local_lsn FROM pg_replication_origin_status WHERE external_id='stable'",
                "SELECT pg_replication_origin_progress('orders', true)::text AS progress",
                "SELECT n FROM replicated ORDER BY n",
            ].map(|sql|db.sql(sql,&[]).unwrap().rows)
        },
    );
    assert_eq!(before[0].len(), 3);
    assert_eq!(after[0].len(), 3);
    assert_eq!(before[1], after[1]);
    assert_eq!(
        before[2][0]["progress"],
        uqa_core::Value::Str("3/30".into())
    );
    assert_eq!(after[2][0]["progress"], uqa_core::Value::Str("4/40".into()));
    assert_ne!(before[3], after[3]);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn sessions_exclude_concurrent_apply_and_release_claims_on_disconnect(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("origin_claim");
    let owner = provider.open(&path);
    owner
        .sql(
            "SELECT pg_replication_origin_create('active');
               SELECT pg_replication_origin_session_setup('active')",
            &[],
        )
        .unwrap();
    let peer = owner.new_session().unwrap();
    for sql in [
        "SELECT pg_replication_origin_session_setup('active')",
        "SELECT pg_replication_origin_advance('active', '8/0')",
        "SELECT pg_replication_origin_drop('active')",
    ] {
        let error = peer.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("55006"), "{error}");
    }
    owner
        .sql(
            "CREATE TABLE applied (value int);
               SELECT pg_replication_origin_xact_setup('9/1',now());
               INSERT INTO applied VALUES (1)",
            &[],
        )
        .unwrap();
    let observe = |session: &Engine| {
        session.sql("SELECT remote_lsn,local_lsn FROM pg_replication_origin_status WHERE external_id='active' AND remote_lsn='9/1' AND local_lsn>'0/0'", &[]).unwrap().rows
    };
    let result = observe(&peer);
    assert_eq!(result.len(), 1);
    drop(owner);
    peer.sql("SELECT pg_replication_origin_session_setup('active')", &[])
        .unwrap();
    drop(peer);
    let reopened = provider.open(&path);
    assert_eq!(observe(&reopened), result);
    assert!(reopened
        .sql(
            "SELECT 1 WHERE pg_replication_origin_session_is_setup()",
            &[]
        )
        .unwrap()
        .rows
        .is_empty());
    reopened
        .sql("SELECT pg_replication_origin_drop('active')", &[])
        .unwrap();
    assert!(observe(&reopened).is_empty());
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn advancing_only_the_origin_invalidates_the_previous_backup_image(#[case] provider: Provider) {
    let (before, after) = super::providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "SELECT pg_replication_origin_create('feed');
                 SELECT pg_replication_origin_advance('feed','1/10')",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("SELECT pg_replication_origin_advance('feed','2/20')", &[])
                .unwrap();
        },
        |db| {
            db.sql(
                "SELECT external_id,remote_lsn::text AS progress,local_lsn
                 FROM pg_catalog.pg_replication_origin_status",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    assert_eq!(before[0]["progress"], uqa_core::Value::Str("1/10".into()));
    assert_eq!(after[0]["progress"], uqa_core::Value::Str("2/20".into()));
}
