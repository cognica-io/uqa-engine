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
            let ids=engine.sql("SELECT * FROM ag_catalog.cypher('reuse_edges',$$ CREATE (n:New), (m:New) RETURN id(n),id(m) $$) AS (a ag_catalog.agtype,b ag_catalog.agtype)", &[]).unwrap().rows;
            assert_eq!(ids[0]["a"], Value::Str("844424930131969".into()));
            assert_eq!(ids[0]["b"], Value::Str("844424930131970".into()));
            let rows = engine
                .sql("SELECT id FROM ag_catalog.ag_label WHERE name='New'", &[])
                .unwrap()
                .rows;
            assert_eq!(rows[0]["id"], Value::Int(3));
        },
        |engine| {
            let edges=engine.sql("SELECT id::text AS edge, start_id::text AS source, end_id::text AS target FROM reuse_edges.\"KEPT\"", &[]).unwrap().rows;
            let label=engine.sql("SELECT name::text AS label FROM ag_catalog.ag_label WHERE id = 3 AND name IN ('Old','New')",&[]).unwrap().rows;
            let [row] = label.as_slice() else {
                panic!("expected one live vertex label {label:?}")
            };
            let Value::Str(name) = &row["label"] else {
                panic!("unexpected label name")
            };
            let join_sql = format!(
                r#"SELECT r.id::text AS edge, a.id::text AS source, b.id::text AS target
                   FROM reuse_edges."KEPT" r
                   JOIN reuse_edges."{name}" a ON r.start_id OPERATOR(ag_catalog.=) a.id
                   JOIN reuse_edges."{name}" b ON r.end_id OPERATOR(ag_catalog.=) b.id"#
            );
            let joined = engine.sql(&join_sql, &[]).unwrap().rows;
            let paths=engine.sql(&format!("SELECT * FROM ag_catalog.cypher('reuse_edges',$$ MATCH (n:{name})-[r:KEPT]->(m:{name}) RETURN id(r),id(n),id(m) $$) AS (edge ag_catalog.agtype,source ag_catalog.agtype,target ag_catalog.agtype)"),&[]).unwrap().rows;
            assert_eq!(edges, joined);
            assert_eq!(edges, paths);
            edges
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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn equal_graphids_keep_their_label_payloads_and_endpoints(#[case] provider: Provider) {
    fn create(db: &crate::Engine, name: &str, first: i32) {
        db.sql(&format!("SELECT ag_catalog.create_graph('{name}')"), &[])
            .unwrap();
        db.sql(&format!("SELECT * FROM ag_catalog.cypher('{name}', $$ CREATE (n:Item {{k:{first}}}), (m:Item {{k:{}}}), (n)-[r:KEPT {{k:{}}}]->(m) RETURN id(n),id(m),id(r) $$) AS (a ag_catalog.agtype,b ag_catalog.agtype,e ag_catalog.agtype)",first+1,first+2),&[]).unwrap();
        db.sql(&format!("SELECT * FROM ag_catalog.cypher('{name}', $$ CREATE (n) RETURN id(n) $$) AS (v ag_catalog.agtype)"),&[]).unwrap();
    }
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            create(db, "separate_a", 1);
            create(db, "separate_b", 2);
        },
        |db| {
            db.sql("SELECT ag_catalog.drop_graph('separate_a',true)", &[])
                .unwrap();
            create(db, "separate_a", 7);
        },
        |db| {
            ["separate_a","separate_b"].map(|name|{
            db.graph_with(name, |store|{
                use uqa_graph::GraphStore as _;
                let vertex = |entry| uqa_graph::make_graphid(3,entry).unwrap();
                let edge = |entry| uqa_graph::make_graphid(4,entry).unwrap();
                let owners = [name.to_owned()].into_iter().collect::<std::collections::BTreeSet<_>>();
                assert_eq!(store.vertex_graphs(vertex(1)).unwrap(),owners);
                assert_eq!(store.edge_graphs(edge(1)).unwrap(),owners);
                assert_eq!(store.vertices().unwrap().len(),3);
                assert_eq!(store.edges().unwrap().len(),1);
                assert_eq!(store.get_vertex(vertex(1)).unwrap().unwrap().vertex_id,vertex(1));
                let rel=store.get_edge(edge(1)).unwrap().unwrap();
                assert_eq!((rel.edge_id,rel.source_id,rel.target_id),(edge(1),vertex(1),vertex(2)));
                for entry in 3..=6 {
                    assert!(store.get_vertex(vertex(entry)).unwrap().is_none());
                    assert!(store.vertex_graphs(vertex(entry)).unwrap().is_empty());
                }
                for entry in 2..=3 {
                    assert!(store.get_edge(edge(entry)).unwrap().is_none());
                    assert!(store.edge_graphs(edge(entry)).unwrap().is_empty());
                }
            }).unwrap().unwrap();
            let data=db.sql(&format!("SELECT * FROM ag_catalog.cypher('{name}', $$ MATCH (n:Item)-[r:KEPT]->(m:Item) RETURN id(n),id(m),id(r),n.k,r.k,m.k $$) AS (a ag_catalog.agtype,b ag_catalog.agtype,c ag_catalog.agtype,s ag_catalog.agtype,r ag_catalog.agtype,t ag_catalog.agtype)"),&[]).unwrap();
            assert_eq!(data.rows.len(),1,"{name}");
            let first=db.sql(&format!("SELECT id::text AS id FROM {name}._ag_label_vertex ORDER BY id LIMIT 1"),&[]).unwrap();
            assert_eq!(first.rows[0]["id"],Value::Str("281474976710657".into()));
            ["a","b","c","s","r","t"].map(|key|data.rows[0][key].clone())
        })
        },
    );
    let expected = |from, edge, to| {
        [
            "844424930131969",
            "844424930131970",
            "1125899906842625",
            from,
            edge,
            to,
        ]
        .map(|value| Value::Str(value.into()))
    };
    assert_eq!(before, [expected("1", "3", "2"), expected("2", "4", "3")]);
    assert_eq!(after, [expected("7", "9", "8"), before[1].clone()]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn direct_graph_writes_resolve_both_endpoints_in_the_selected_graph(#[case] provider: Provider) {
    use uqa_core::{Edge, Vertex};
    use uqa_graph::GraphStore as _;

    let vertex = |entry| uqa_graph::make_graphid(3, entry).unwrap();
    let edge = |entry| uqa_graph::make_graphid(4, entry).unwrap();
    let connect = || Edge::new(edge(2), vertex(1), vertex(3), "KEPT");
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            for (name, pattern) in [
                (
                    "first_graph",
                    "CREATE (n:Item {k:1}), (m:Item {k:2}), (n)-[r:KEPT]->(m)",
                ),
                ("second_graph", "CREATE (n:Item {k:3}), (n)-[r:KEPT]->(n)"),
            ] {
                db.sql(&format!("SELECT ag_catalog.create_graph('{name}')"), &[])
                    .unwrap();
                db.sql(&format!("SELECT * FROM ag_catalog.cypher('{name}', $$ {pattern} RETURN id(n) $$) AS (v ag_catalog.agtype)"),&[]).unwrap();
            }
        },
        |db| {
            let graph = "second_graph";
            assert!(db.add_graph_edge(connect(), graph).is_err());
            db.sql("BEGIN", &[]).unwrap();
            for (entry, k) in [(3, 13), (2, 12)] {
                let mut item = Vertex::new(vertex(entry), "Item");
                item.properties.insert("k".into(), Value::Int(k));
                db.add_graph_vertex(item, graph).unwrap();
            }
            db.add_graph_edge(connect(), graph).unwrap();
            db.sql("COMMIT", &[]).unwrap();
        },
        |db| {
            ["first_graph", "second_graph"].map(|name| {
                db.graph_with(name, |store| {
                    let vertices = store
                        .vertices()
                        .unwrap()
                        .into_values()
                        .map(|v| (v.vertex_id, v.properties["k"].clone()))
                        .collect::<Vec<_>>();
                    let edges = store
                        .edges()
                        .unwrap()
                        .into_values()
                        .map(|e| (e.edge_id, e.source_id, e.target_id))
                        .collect::<Vec<_>>();
                    (vertices, edges)
                })
                .unwrap()
                .unwrap()
            })
        },
    );
    let item = |id, k| (vertex(id), Value::Int(k));
    let link = |id, to| (edge(id), vertex(1), vertex(to));
    assert_eq!(
        before,
        [
            (vec![item(1, 1), item(2, 2)], vec![link(1, 2)]),
            (vec![item(1, 3)], vec![link(1, 1)])
        ]
    );
    assert_eq!(
        after,
        [
            before[0].clone(),
            (
                vec![item(1, 3), item(2, 12), item(3, 13)],
                vec![link(1, 1), link(2, 3)]
            )
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn label_row_versions_survive_rollback_rename_and_restore(#[case] provider: Provider) {
    let (initial, current) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("SELECT ag_catalog.create_graph('versions')", &[])
                .unwrap();
            db.sql("SELECT * FROM ag_catalog.cypher('versions', $$CREATE (a:Item {k:1}), (b:Item {k:2}), (c:Item {k:3}), (a)-[:Link]->(c), (a)-[:Link]->(c)$$) AS (v ag_catalog.agtype)",&[]).unwrap();
        },
        |db| {
            let update="SELECT * FROM ag_catalog.cypher('versions', $$MATCH(n:Item) SET n.k=7 RETURN id(n)$$) AS (v ag_catalog.agtype) LIMIT 1";
            db.sql(update, &[]).unwrap();
            db.sql("BEGIN", &[]).unwrap();
            db.sql(update, &[]).unwrap();
            db.sql("ROLLBACK", &[]).unwrap();
            db.sql("SELECT * FROM ag_catalog.cypher('versions', $$MATCH (n:Item {k:2}) DELETE n$$) AS (v ag_catalog.agtype)",&[]).unwrap();
            db.sql("SELECT * FROM ag_catalog.cypher('versions', $$CREATE (:Item {k:4})$$) AS (v ag_catalog.agtype)",&[]).unwrap();
            db.sql("SELECT * FROM ag_catalog.cypher('versions', $$MATCH (a)-[r:Link]->(c) SET r.k=3 RETURN id(r)$$) AS (v ag_catalog.agtype) LIMIT 1",&[]).unwrap();
            db.sql(
                "SELECT ag_catalog.alter_graph('versions','RENAME','moved')",
                &[],
            )
            .unwrap();
        },
        |db| {
            let graph = if db.has_graph("moved").unwrap() {
                "moved"
            } else {
                "versions"
            };
            let scan = |label: &str| {
                db.sql(&format!(r#"SELECT id FROM "{graph}"."{label}""#), &[])
                    .unwrap()
                    .rows
                    .into_iter()
                    .map(|row| {
                        let Value::Int(value) = row["id"] else {
                            panic!("invalid graphid")
                        };
                        uqa_graph::graphid_sequence(value.cast_unsigned())
                    })
                    .collect::<Vec<_>>()
            };
            let matched = |pattern: &str, target: &str| {
                db.sql(&format!("SELECT * FROM ag_catalog.cypher('{graph}', $$MATCH {pattern} RETURN id({target})$$) AS (v ag_catalog.agtype)"),&[]).unwrap().rows.into_iter()
                .map(|row|{
                    let Value::Str(value)=&row["v"] else{panic!("invalid agtype")};
                    uqa_graph::graphid_sequence(value.parse().unwrap())
                }).collect::<Vec<_>>()
            };
            let vertices = scan("Item");
            assert_eq!(matched("(n:Item)", "n"), vertices);
            assert_eq!(matched("(a)-[r:Link]->(c)", "r"), [1, 2]);
            (vertices, scan("Link"))
        },
    );
    assert_eq!(initial, (vec![1, 2, 3], vec![1, 2]));
    assert_eq!(current, (vec![3, 1, 4], vec![2, 1]));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn graph_rows_keep_typed_fields_and_numeric_annotations(#[case] provider: Provider) {
    use Value::{Int, Null, Str};

    let (initial, current) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(r#"CREATE TABLE graph_items (n int PRIMARY KEY, item ag_catalog.agtype, v ag_catalog.vertex, e ag_catalog.edge);
            INSERT INTO graph_items VALUES
              (1, '0.10::numeric', ROW('1'::ag_catalog.graphid,'"T"'::ag_catalog.agtype,'{}'::ag_catalog.agtype)::ag_catalog.vertex, NULL),
              (2, '{"n": 3.400}', NULL, ROW('3'::ag_catalog.graphid,'"L"'::ag_catalog.agtype,'2'::ag_catalog.graphid,'1'::ag_catalog.graphid,'{}'::ag_catalog.agtype)::ag_catalog.edge),
              (3, '"keep"', NULL, NULL);
            CREATE VIEW graph_fields AS SELECT n, item, (v).id AS vid, (e).start_id AS src, (e).end_id AS dst FROM graph_items"#,&[]).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE graph_items SET item='[1.0,2.00::numeric]' WHERE n=1;
                DELETE FROM graph_items WHERE n=2;
                INSERT INTO graph_items VALUES (4,'null',NULL,NULL)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("SELECT * FROM graph_fields ORDER BY n", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|r| {
                    ["n", "item", "vid", "src", "dst"].map(|k| match &r[k] {
                        Value::Datum(datum) => uqa_sql::expr::datums::read(datum).unwrap(),
                        value => value.clone(),
                    })
                })
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        [
            [Int(1), Str("0.10::numeric".into()), Int(1), Null, Null],
            [Int(2), Str(r#"{"n": 3.4}"#.into()), Null, Int(1), Int(2)],
            [Int(3), Str(r#""keep""#.into()), Null, Null, Null],
        ]
    );
    assert_eq!(
        current,
        [
            [
                Int(1),
                Str("[1.0, 2.00::numeric]".into()),
                Int(1),
                Null,
                Null
            ],
            initial[2].clone(),
            [Int(4), Str("null".into()), Null, Null, Null],
        ]
    );
}
