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
        |engine| {
            engine.sql("CREATE SCHEMA seq_bak;
         CREATE SEQUENCE seq_bak.descending AS smallint START 10 INCREMENT -2 MINVALUE -20 MAXVALUE 30 CACHE 7 CYCLE;
         CREATE TABLE seq_bak.accounts (id bigint GENERATED ALWAYS AS IDENTITY);
         CREATE SEQUENCE seq_bak.obsolete;
         SELECT nextval('seq_bak.descending');
         SELECT ag_catalog.create_graph('seq_graph');
         SELECT ag_catalog.create_vlabel('seq_graph','Person')", &[]).unwrap();
        },
        |engine| {
            engine.sql("ALTER SEQUENCE seq_bak.descending AS integer START 4 INCREMENT -3 MINVALUE -99 MAXVALUE 74 CACHE 3 NO CYCLE;
         ALTER SEQUENCE seq_bak.descending RENAME TO successor;
         DROP TABLE seq_bak.accounts;
         DROP SEQUENCE seq_bak.obsolete;
         CREATE SEQUENCE seq_bak.added AS smallint;
         SELECT ag_catalog.drop_label('seq_graph','Person');
         SELECT ag_catalog.create_vlabel('seq_graph','Company')", &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT n.nspname, c.relname, s.seqrelid, s.seqtypid, s.seqstart,
                        s.seqincrement, s.seqmax, s.seqmin, s.seqcache, s.seqcycle
                 FROM pg_sequence s JOIN pg_class c ON c.oid = s.seqrelid
                 JOIN pg_namespace n ON n.oid = c.relnamespace
                 WHERE n.nspname IN ('seq_bak','seq_graph')
                 ORDER BY n.nspname,c.relname",
                    &[],
                )
                .unwrap()
                .rows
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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_images_preserve_wrapped_graph_ids(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql("SELECT ag_catalog.create_graph('restored_cycle')", &[])
                .unwrap();
            engine
                .graph_with_mut("restored_cycle", |graph| {
                    let mut registry = graph.label_registry("restored_cycle")?;
                    registry.next_label_id = 65_535;
                    graph.import_label_registry("restored_cycle", &registry)
                })
                .unwrap()
                .unwrap();
            engine
                .sql(
                    "SELECT ag_catalog.create_vlabel('restored_cycle','Last')",
                    &[],
                )
                .unwrap();
            engine.sql("SELECT * FROM ag_catalog.cypher('restored_cycle', $$ CREATE (n:Last) RETURN id(n) $$) AS (v ag_catalog.agtype)", &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT ag_catalog.create_vlabel('restored_cycle', 'Reused')",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let rows = engine
                .sql("SELECT id::text AS v FROM restored_cycle.\"Last\"", &[])
                .unwrap()
                .rows;
            assert_eq!(rows[0]["v"], Value::Str("-281474976710655".into()));
            let last = engine.sql("SELECT last_value AS v FROM pg_sequences WHERE schemaname='restored_cycle' AND sequencename='_label_id_seq'", &[]).unwrap().rows;
            let labels = engine.sql("SELECT name, id FROM ag_catalog.ag_label WHERE graph=(SELECT graphid FROM ag_catalog.ag_graph WHERE name='restored_cycle') ORDER BY id", &[]).unwrap().rows;
            (last[0]["v"].clone(), labels)
        },
    );
    assert_eq!(before.0, Value::Int(65_535));
    assert_eq!(after.0, Value::Int(3));
    assert_eq!(after.1[2]["name"], Value::Str("Reused".into()));
    assert_eq!(after.1[2]["id"], Value::Int(3));
}
