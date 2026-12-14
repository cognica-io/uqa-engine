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
        let error = db
            .sql("INSERT INTO shadow.named_positions(n) VALUES (-1)", &[])
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("23514"), "{error}");
        [
            "SELECT pos, delta, history FROM changes ORDER BY pos",
            "SELECT pos, pos-delta AS span FROM changes WHERE pos >= '80000000/0' ORDER BY pos",
            "SELECT pos FROM changes WHERE pos='FFFFFFFF/FFFFFFFF'",
            "SELECT pg_get_expr(adbin,adrelid) FROM pg_attrdef WHERE adrelid='changes'::regclass",
            "SELECT n, pos FROM shadow.named_positions ORDER BY n",
            "SELECT pg_typeof(n)::text, n::text FROM shadow.record_result",
            "SELECT pg_typeof(n)::text, n::text FROM shadow.grouped_result",
            "SELECT a::text AS matrix FROM shadow.matrix_result",
            "SELECT a::text AS matrix FROM shadow.grouped_matrix_result",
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
                     ('80000000/0','{}'), ('FFFFFFFF/FFFFFFFF','{80000000/0,0/0}');
                 CREATE SCHEMA shadow;
                 CREATE DOMAIN shadow.pg_lsn AS integer CHECK (VALUE > 0);
                 SET search_path = shadow, pg_catalog;
                 CREATE TABLE shadow.named_positions(n pg_lsn, pos pg_catalog.pg_lsn);
                 CREATE FUNCTION shadow.domain_record() RETURNS record LANGUAGE SQL AS $$ SELECT 7::shadow.pg_lsn $$;
                 CREATE VIEW shadow.record_result AS SELECT n FROM shadow.domain_record() AS t(n pg_lsn);
                 CREATE VIEW shadow.grouped_result AS SELECT n FROM ROWS FROM (shadow.domain_record() AS (n pg_lsn)) AS t;
                 CREATE FUNCTION shadow.matrix_record() RETURNS record LANGUAGE SQL AS $$ SELECT ARRAY[[1,2],[3,4]] $$;
                 CREATE VIEW shadow.matrix_result AS SELECT a FROM shadow.matrix_record() AS t(a integer[][]);
                 CREATE VIEW shadow.grouped_matrix_result AS SELECT a FROM ROWS FROM (shadow.matrix_record() AS (a integer[][])) AS t;
                 RESET search_path;
                 INSERT INTO shadow.named_positions VALUES (1,'0/FF'),(2,'1/0'),(3,'FFFFFFFF/FFFFFFFF')",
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
             INSERT INTO changes(pos) VALUES('1/0');
             DELETE FROM shadow.named_positions WHERE n=2;
             UPDATE shadow.named_positions SET pos=pos+1 WHERE n=1;
             INSERT INTO shadow.named_positions VALUES (4,'80000000/0')",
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
    assert_ne!(initial[4], changed[4]);
    assert_eq!(initial[4][2], changed[4][1]);
    assert_eq!(initial[5], initial[6]);
    assert_eq!(initial[7], initial[8]);
    assert_eq!(
        initial[7][0]["matrix"],
        uqa_core::Value::Str("{{1,2},{3,4}}".into())
    );
    assert_eq!(initial[5..], changed[5..]);
    assert_eq!(
        initial[5][0]["pg_typeof"],
        uqa_core::Value::Str("shadow.pg_lsn".into())
    );
}
