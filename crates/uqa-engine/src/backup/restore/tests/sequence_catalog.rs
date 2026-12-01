//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_images_preserve_sequence_catalog(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        "CREATE SCHEMA seq_bak;
         CREATE SEQUENCE seq_bak.descending AS smallint START 10 INCREMENT -2 MINVALUE -20 MAXVALUE 30 CACHE 7 CYCLE;
         CREATE TABLE seq_bak.accounts (id bigint GENERATED ALWAYS AS IDENTITY);
         CREATE SEQUENCE seq_bak.obsolete;
         SELECT nextval('seq_bak.descending');
         SELECT ag_catalog.create_graph('seq_graph');
         SELECT ag_catalog.create_vlabel('seq_graph','Person')",
        "ALTER SEQUENCE seq_bak.descending AS integer START 4 INCREMENT -3 MINVALUE -99 MAXVALUE 74 CACHE 3 NO CYCLE;
         ALTER SEQUENCE seq_bak.descending RENAME TO successor;
         DROP TABLE seq_bak.accounts;
         DROP SEQUENCE seq_bak.obsolete;
         CREATE SEQUENCE seq_bak.added AS smallint;
         SELECT ag_catalog.drop_label('seq_graph','Person');
         SELECT ag_catalog.create_vlabel('seq_graph','Company')",
        |engine| {
            engine.sql(
                "SELECT n.nspname, c.relname, s.seqrelid, s.seqtypid, s.seqstart,
                        s.seqincrement, s.seqmax, s.seqmin, s.seqcache, s.seqcycle
                 FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname IN ('seq_bak','seq_graph')
                 ORDER BY n.nspname,c.relname", &[],
            ).unwrap().rows
        },
    );
    let names = |rows: &[uqa_sql::ResultRow]| {
        rows.iter()
            .map(|row| row["relname"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&initial),
        [
            "accounts_id_seq",
            "descending",
            "obsolete",
            "Person_id_seq",
            "_ag_label_edge_id_seq",
            "_ag_label_vertex_id_seq",
            "_label_id_seq"
        ]
        .map(|name| Value::Str(name.into()))
    );
    assert_eq!(
        names(&changed),
        [
            "added",
            "successor",
            "Company_id_seq",
            "_ag_label_edge_id_seq",
            "_ag_label_vertex_id_seq",
            "_label_id_seq"
        ]
        .map(|name| Value::Str(name.into()))
    );
    assert_eq!(initial[1]["seqrelid"], changed[1]["seqrelid"]);
    assert_eq!(initial[1]["seqtypid"], Value::Int(21));
    assert_eq!(changed[1]["seqtypid"], Value::Int(23));
    assert_eq!(initial[1]["seqcycle"], Value::Bool(true));
    assert_eq!(changed[1]["seqcycle"], Value::Bool(false));
}
