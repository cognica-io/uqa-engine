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
fn restores_preserve_positions_defaults_and_indexes(#[case] provider: Provider) {
    let observe = |db: &Engine| {
        [
            "SELECT pos, delta, history FROM changes ORDER BY pos",
            "SELECT pos, pos-delta AS span FROM changes WHERE pos >= '80000000/0' ORDER BY pos",
            "SELECT pos FROM changes WHERE pos='FFFFFFFF/FFFFFFFF'",
            "SELECT pg_get_expr(adbin,adrelid) FROM pg_attrdef WHERE adrelid='changes'::regclass",
        ]
        .map(|sql| db.sql(sql, &[]).unwrap().rows)
    };
    let (initial, changed) = compare_source_restores(
        provider,
        |path| {
            let db = provider.open(path);
            db.sql(
                "CREATE TABLE changes(pos pg_lsn PRIMARY KEY, delta pg_lsn DEFAULT pg_lsn('0/2'), history pg_lsn[]);
                 INSERT INTO changes(pos,history) VALUES ('0/1','{0/1,NULL}'),('0/F',NULL),
                     ('80000000/0','{}'), ('FFFFFFFF/FFFFFFFF','{80000000/0,0/0}')",
                &[],
            )
            .unwrap();
            if matches!(provider, Provider::Memory) {
                return db;
            }
            let before = observe(&db);
            drop(db);
            let reopened = provider.open(path);
            assert_eq!(observe(&reopened), before);
            reopened
        },
        |db| {
            db.sql(
                "DELETE FROM changes WHERE pos='0/1';
             UPDATE changes SET delta=pos-1,history=ARRAY[pos] WHERE pos='80000000/0';
             ALTER TABLE changes ALTER delta SET DEFAULT pg_catalog.pg_lsn('0/3'::text);
             INSERT INTO changes(pos) VALUES('1/0')",
                &[],
            )
            .unwrap();
        },
        observe,
    );
    assert_ne!(initial, changed);
    assert_eq!(initial[2], changed[2]);
    assert_eq!(changed[2].len(), 1);
    assert_ne!(initial[3], changed[3]);
}
