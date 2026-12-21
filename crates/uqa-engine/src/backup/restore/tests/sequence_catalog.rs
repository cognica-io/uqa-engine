//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;
use uqa_sql::{catalog::type_metadata::pg_type_oid, ColumnType};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_keep_the_selected_domain_and_generated_sequence(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE SCHEMA types;
                 CREATE DOMAIN types.serial AS integer CHECK (VALUE > 0);
                 CREATE TABLE items (a integer, b serial);
                 INSERT INTO items(a) VALUES (1), (2)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SET search_path = public, types, pg_catalog;
                 ALTER TABLE items ALTER COLUMN a TYPE serial;
                 DELETE FROM items WHERE a = 1;
                 INSERT INTO items(a) VALUES (3);
                 RESET search_path",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "SELECT pg_typeof(a)::text AS ty, a, b FROM items ORDER BY a",
                &[],
            )
            .unwrap()
            .rows
        },
    );
    assert_eq!(before[0]["ty"], Value::Str("integer".into()));
    assert_eq!(after[0]["ty"], Value::Str("types.serial".into()));
    assert_eq!(before[1]["b"], after[0]["b"]);
    assert_eq!(after[1]["b"], Value::Int(3));
}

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
         CREATE DOMAIN seq_bak.int4 AS bigint;
         CREATE SEQUENCE seq_bak.descending AS int2 START 10 INCREMENT -2 MINVALUE -20 MAXVALUE 30 CACHE 7 CYCLE;
         CREATE TABLE seq_bak.accounts (id bigint GENERATED ALWAYS AS IDENTITY);
         CREATE SEQUENCE seq_bak.obsolete;
         SELECT nextval('seq_bak.descending');
         SELECT ag_catalog.create_graph('seq_graph');
         SELECT ag_catalog.create_vlabel('seq_graph','Person')", &[]).unwrap();
        },
        |engine| {
            engine
                .sql("SET search_path = seq_bak, pg_catalog", &[])
                .unwrap();
            let error = engine
                .sql("ALTER SEQUENCE seq_bak.descending AS int4", &[])
                .unwrap_err();
            assert_eq!(error.sqlstate(), Some("22023"), "{error}");
            engine.sql("ALTER SEQUENCE seq_bak.descending AS pg_catalog.int4 START 4 INCREMENT -3 MINVALUE -99 MAXVALUE 74 CACHE 3 NO CYCLE;
         ALTER SEQUENCE seq_bak.descending RENAME TO successor;
         DROP TABLE seq_bak.accounts;
         DROP SEQUENCE seq_bak.obsolete;
         CREATE SEQUENCE seq_bak.added AS smallint;
         RESET search_path;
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
    assert_eq!(
        initial[1]["seqtypid"],
        Value::Int(pg_type_oid(&ColumnType::SmallInteger))
    );
    assert_eq!(
        changed[1]["seqtypid"],
        Value::Int(pg_type_oid(&ColumnType::Integer))
    );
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
            engine
                .graph_with_mut("restored_cycle", |graph| {
                    let mut registry = graph.label_registry("restored_cycle")?;
                    registry
                        .sequences
                        .insert(65_535, uqa_graph::MAX_GRAPHID_SEQUENCE - 1);
                    graph.import_label_registry("restored_cycle", &registry)
                })
                .unwrap()
                .unwrap();
            engine.sql("SELECT * FROM ag_catalog.cypher('restored_cycle', $$ CREATE (n:Last) RETURN id(n) $$) AS (v ag_catalog.agtype)", &[]).unwrap();
        },
        |engine| {
            let rows = engine
                .sql(
                    "SELECT id::text AS v FROM restored_cycle.\"Last\" ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            let ids: Vec<_> = rows.into_iter().map(|row| row["v"].clone()).collect();
            let last = engine.sql("SELECT last_value AS v FROM pg_sequences WHERE schemaname='restored_cycle' AND sequencename='_label_id_seq'", &[]).unwrap().rows;
            let labels = engine.sql("SELECT name, id FROM ag_catalog.ag_label WHERE graph=(SELECT graphid FROM ag_catalog.ag_graph WHERE name='restored_cycle') ORDER BY id", &[]).unwrap().rows;
            (last[0]["v"].clone(), labels, ids)
        },
    );
    assert_eq!(before.0, Value::Int(65_535));
    assert_eq!(after.0, Value::Int(3));
    assert_eq!(after.1[2]["name"], Value::Str("Reused".into()));
    assert_eq!(after.1[2]["id"], Value::Int(3));
    assert_eq!(before.2, [Value::Str("-281474976710655".into())]);
    assert_eq!(
        after.2,
        [
            Value::Str("-281474976710655".into()),
            Value::Str("-1".into())
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn age_label_reservations_keep_committed_backup_boundaries(#[case] provider: Provider) {
    use super::{
        capture, finish_capture, prepare, providers::destination, BackupOptions, Engine,
        RestoreOptions, StorageReadControl,
    };
    let directory = tempfile::tempdir().unwrap();
    let store = super::repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    let run = |sql: &str| source.sql(sql, &[]).unwrap();
    run("SET search_path=ag_catalog,public; SELECT create_graph('reserved')");
    let parent = capture(&source, &store, None);
    let control = StorageReadControl::with_limit(32 << 20);
    let mut options = BackupOptions::new(32 << 20, 16 << 20);
    options.parent = Some(parent.backup());
    run("BEGIN; SELECT create_vlabel('reserved','Private')");
    let create_vertex = "SELECT * FROM ag_catalog.cypher('reserved', $$ CREATE (n) RETURN id(n) $$) AS (v ag_catalog.agtype)";
    run(create_vertex);
    let pinned = source.begin_backup(&store, options, &control).unwrap();
    run("SELECT create_vlabel('reserved','Later')");
    run(create_vertex);
    run("ROLLBACK");
    let child = finish_capture(pinned);
    let after = capture(&source, &store, Some(child.backup()));
    let independent = capture(&source, &store, None);
    drop(source);
    for (name, root, last) in [
        ("initial", parent, 2),
        ("during", child, 3),
        ("after", after, 4),
        ("full", independent, 4),
    ] {
        let mut job = Engine::new()
            .begin_restore(
                &store,
                root.backup(),
                destination(provider, &directory.path().join(name)),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        let read = |sql: &str| restored.sql(sql, &[]).unwrap().rows;
        assert!(
            read("SELECT id FROM ag_catalog.ag_label WHERE name IN ('Private','Later')").is_empty(),
            "{name}"
        );
        assert_eq!(read("SELECT last_value AS v FROM pg_sequences WHERE schemaname='reserved' AND sequencename='_label_id_seq'")[0]["v"], Value::Int(last), "{name}");
        let entries = last - 2;
        assert_eq!(read("SELECT last_value AS v FROM pg_sequences WHERE schemaname='reserved' AND sequencename='_ag_label_vertex_id_seq'")[0]["v"],
            if entries == 0 { Value::Null } else { Value::Int(entries) }, "{name}");
        assert!(
            read("SELECT id FROM reserved._ag_label_vertex").is_empty(),
            "{name}"
        );
        assert_eq!(
            read(create_vertex)[0]["v"],
            Value::Str((281_474_976_710_657 + entries).to_string()),
            "{name}"
        );
        read("SELECT ag_catalog.create_vlabel('reserved','After')");
        assert_eq!(
            read("SELECT id FROM ag_catalog.ag_label WHERE name='After'")[0]["id"],
            Value::Int(last + 1),
            "{name}"
        );
    }
    assert_eq!(control.memory().used(), 0);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reused_vertex_label_ids_preserve_edges_in_full_and_incremental_backups(
    #[case] provider: Provider,
) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("SELECT ag_catalog.create_graph('reuse_edges'); SELECT ag_catalog.create_vlabel('reuse_edges','Old')", &[]).unwrap();
            engine.sql("SELECT * FROM ag_catalog.cypher('reuse_edges',$$ CREATE (a:Old), (b:Old), (a)-[r:KEPT]->(b) RETURN id(r) $$) AS (v ag_catalog.agtype)", &[]).unwrap();
        },
        |engine| {
            engine
                .sql("SELECT ag_catalog.drop_label('reuse_edges','Old')", &[])
                .unwrap();
            advance_to_next_label_cycle(engine, "reuse_edges");
            engine
                .sql("SELECT ag_catalog.create_vlabel('reuse_edges','New')", &[])
                .unwrap();
            engine.sql("SELECT * FROM ag_catalog.cypher('reuse_edges',$$ CREATE (n:New) RETURN id(n) $$) AS (v ag_catalog.agtype)", &[]).unwrap();
            let rows = engine
                .sql("SELECT id FROM ag_catalog.ag_label WHERE name='New'", &[])
                .unwrap()
                .rows;
            assert_eq!(rows[0]["id"], Value::Int(3));
        },
        |engine| {
            engine.sql("SELECT id::text AS edge, start_id::text AS source, end_id::text AS target FROM reuse_edges.\"KEPT\"", &[]).unwrap().rows
        },
    );
    assert_eq!(before, after);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["edge"], Value::Str("1125899906842625".into()));
    assert_eq!(after[0]["source"], Value::Str("844424930131969".into()));
    assert_eq!(after[0]["target"], Value::Str("844424930131970".into()));
}

fn advance_to_next_label_cycle(engine: &crate::Engine, graph: &str) {
    engine
        .graph_with_mut(graph, |store| {
            let mut registry = store.label_registry(graph)?;
            registry.next_label_id = u64::from(uqa_graph::MAX_GRAPHID_LABEL_ID) + 1;
            store.import_label_registry(graph, &registry)
        })
        .unwrap()
        .unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn recreated_label_starts_with_an_uncalled_sequence_on_every_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("SELECT ag_catalog.create_graph('renew'); SELECT ag_catalog.create_vlabel('renew','Item')",&[]).unwrap();
            engine.sql("SELECT * FROM ag_catalog.cypher('renew',$$CREATE (n:Item) RETURN id(n)$$) AS (v ag_catalog.agtype)",&[]).unwrap();
        },
        |engine| {
            engine
                .sql("SELECT ag_catalog.drop_label('renew','Item')", &[])
                .unwrap();
            advance_to_next_label_cycle(engine, "renew");
            engine
                .sql("SELECT ag_catalog.create_vlabel('renew','Item')", &[])
                .unwrap();
        },
        |engine| {
            let label = engine
                .sql("SELECT id FROM ag_catalog.ag_label WHERE name='Item'", &[])
                .unwrap()
                .rows;
            let counter=engine.sql("SELECT last_value FROM pg_sequences WHERE schemaname='renew' AND sequencename='Item_id_seq'",&[]).unwrap().rows;
            assert_eq!((label.len(), counter.len()), (1, 1));
            (label[0]["id"].clone(), counter[0]["last_value"].clone())
        },
    );
    assert_eq!(
        before,
        (
            Value::Int(i64::from(uqa_graph::FIRST_USER_LABEL_ID)),
            Value::Int(1)
        )
    );
    assert_eq!(after, (before.0, Value::Null));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_label_defaults_preserve_the_declared_graph(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("SELECT ag_catalog.create_graph('initial'); SELECT ag_catalog.create_vlabel('initial','Item')",&[]).unwrap();
        },
        |db| {
            db.sql("SELECT ag_catalog.alter_graph('initial','RENAME','moved'); SELECT ag_catalog.create_elabel('moved','Kept')",&[]).unwrap();
        },
        |db| {
            let graphs = db.list_graphs().unwrap();
            let [graph] = graphs.as_slice() else {
                panic!("one graph")
            };
            let labels = db.list_graph_labels(graph).unwrap().unwrap();
            labels
                .into_iter()
                .map(|label| {
                    (
                        label.name,
                        label.default_graph.unwrap_or_else(|| graph.clone()),
                    )
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        },
    );
    assert_eq!(before["Item"], "initial");
    for (name, origin) in before {
        assert_eq!(after[&name], origin);
    }
    assert_eq!(after["Kept"], "moved");
}
