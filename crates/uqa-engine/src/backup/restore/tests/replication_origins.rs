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
