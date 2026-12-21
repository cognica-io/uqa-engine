//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::postgresql(include_str!("../../../../tests/parity/pg18/sequence_catalog_oracle.expected.json"))]
#[case::apache_age(include_str!("../../../../tests/parity/pg18/age_sequence_catalog_oracle.expected.json"))]
#[case::relation_sequences(include_str!("../../../../tests/parity/pg18/age_graph_relation_sequences.expected.json"))]
fn sequence_catalog_matches_postgresql_18(
    #[case] transcript: &str,
    #[values(0, 1, 2, 3)] provider: usize,
) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(&engine, transcript);
}

fn advance_label_position(engine: &uqa_engine::Engine, graph_name: &str, position: u64) {
    engine
        .graph_with_mut(graph_name, |graph| {
            let mut registry = graph.label_registry(graph_name)?;
            registry.next_label_id = position;
            graph.import_label_registry(graph_name, &registry)
        })
        .unwrap()
        .unwrap();
}

#[rstest::rstest]
fn age_label_allocation_wraps_and_returns_signed_graphids(#[values(0, 1, 2, 3)] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    engine
        .sql("SET search_path = ag_catalog, public", &[])
        .unwrap();
    engine
        .sql("SELECT create_graph('wrap_check')", &[])
        .unwrap();
    let scalar = |sql: &str| engine.sql(sql, &[]).unwrap().rows[0]["v"].clone();
    advance_label_position(&engine, "wrap_check", 32_767);
    for (label, expected) in [
        ("At32767", 32_767),
        ("At32768", 32_768),
        ("At65535", 65_535),
        ("AfterWrap", 3),
    ] {
        if expected == 65_535 {
            advance_label_position(&engine, "wrap_check", 65_535);
        }
        engine
            .sql(
                &format!("SELECT create_vlabel('wrap_check','{label}')"),
                &[],
            )
            .unwrap();
        assert_eq!(
            scalar(&format!(
                "SELECT id AS v FROM ag_label WHERE name='{label}'"
            )),
            Value::Int(expected)
        );
        assert_eq!(scalar("SELECT last_value AS v FROM pg_sequences WHERE schemaname='wrap_check' AND sequencename='_label_id_seq'"), Value::Int(expected));
    }
    for (label, expected) in [
        ("At32767", "9223090561878065153"),
        ("At32768", "-9223372036854775807"),
        ("At65535", "-281474976710655"),
    ] {
        assert_eq!(scalar(&format!("SELECT * FROM cypher('wrap_check', $$ CREATE (n:{label}) RETURN id(n) $$) AS (v agtype)")), Value::Str(expected.into()));
        assert_eq!(
            scalar(&format!("SELECT id::text AS v FROM wrap_check.\"{label}\"")),
            Value::Str(expected.into())
        );
    }
}

#[rstest::rstest]
fn age_label_rollback_consumes_the_last_id_before_wrap(#[values(0, 1, 2, 3)] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    engine
        .sql(
            "SET search_path = ag_catalog, public; SELECT create_graph('wrap_rollback')",
            &[],
        )
        .unwrap();
    advance_label_position(&engine, "wrap_rollback", 65_535);
    engine
        .sql(
            "BEGIN; SELECT create_vlabel('wrap_rollback','Undone'); ROLLBACK",
            &[],
        )
        .unwrap();
    let scalar = |sql: &str| engine.sql(sql, &[]).unwrap().rows[0]["v"].clone();
    assert_eq!(
        scalar("SELECT count(*) AS v FROM ag_label WHERE name='Undone'"),
        Value::Int(0)
    );
    assert_eq!(scalar("SELECT last_value AS v FROM pg_sequences WHERE schemaname='wrap_rollback' AND sequencename='_label_id_seq'"), Value::Int(65_535));
    engine
        .sql("SELECT create_vlabel('wrap_rollback','After')", &[])
        .unwrap();
    assert_eq!(
        scalar("SELECT id AS v FROM ag_label WHERE name='After'"),
        Value::Int(3)
    );
}

#[rstest::rstest]
fn age_label_sequence_follows_the_original_graph_across_savepoints(
    #[values(0, 1, 2, 3)] provider: usize,
) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    let run = |sql: &str| engine.sql(sql, &[]).unwrap();
    let last = || {
        run("SELECT last_value AS v FROM pg_sequences WHERE schemaname='reserve_tx_ref' AND sequencename='_label_id_seq'").rows[0]["v"].clone()
    };
    run("SET search_path=ag_catalog,public; SELECT create_graph('reserve_tx_ref')");
    run("BEGIN;
         SELECT create_vlabel('reserve_tx_ref','Outer');
         SAVEPOINT keep_outer;
         SELECT alter_graph('reserve_tx_ref','RENAME','reserve_tx_renamed');
         SELECT create_vlabel('reserve_tx_renamed','Inner');
         ROLLBACK TO keep_outer");
    assert_eq!(last(), Value::Int(4));
    assert_eq!(
        run("SELECT id FROM ag_label WHERE name='Outer'").rows[0]["id"],
        Value::Int(3)
    );
    assert!(run("SELECT id FROM ag_label WHERE name='Inner'")
        .rows
        .is_empty());
    run("SELECT drop_graph('reserve_tx_ref',true); SELECT create_graph('reserve_tx_ref');
         SELECT create_vlabel('reserve_tx_ref','One'); SELECT create_vlabel('reserve_tx_ref','Two');
         SELECT create_vlabel('reserve_tx_ref','Three'); SELECT create_vlabel('reserve_tx_ref','Four')");
    assert_eq!(last(), Value::Int(6));
    run("ROLLBACK");
    assert_eq!(last(), Value::Int(4));
    assert!(run(
        "SELECT id FROM ag_label WHERE name IN ('Outer','Inner','One','Two','Three','Four')"
    )
    .rows
    .is_empty());
    run("SELECT create_vlabel('reserve_tx_ref','After')");
    assert_eq!(
        run("SELECT id FROM ag_label WHERE name='After'").rows[0]["id"],
        Value::Int(5)
    );
}

#[rstest::rstest]
fn age_rolled_back_vertex_consumes_its_label_sequence(#[values(0, 1, 2, 3)] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    let run = |sql: &str| engine.sql(sql, &[]).unwrap();
    run("SET search_path=ag_catalog,public; SELECT create_graph('entity_ids'); SELECT create_vlabel('entity_ids','Item')");
    let create =
        "SELECT * FROM cypher('entity_ids', $$ CREATE (n:Item) RETURN id(n) $$) AS (v agtype)";
    run("BEGIN");
    assert_eq!(
        run(create).rows[0]["v"],
        Value::Str("844424930131969".into())
    );
    run("ROLLBACK");
    assert!(run("SELECT id FROM entity_ids.\"Item\"").rows.is_empty());
    assert_eq!(run("SELECT last_value AS v FROM pg_sequences WHERE schemaname='entity_ids' AND sequencename='Item_id_seq'").rows[0]["v"], Value::Int(1));
    assert_eq!(
        run(create).rows[0]["v"],
        Value::Str("844424930131970".into())
    );
}

// Two sessions share the sequence but insert different rows. One writer can
// commit before the transaction that reserved the preceding entry.
#[rstest::rstest]
fn independent_label_entries_can_commit_in_reverse_order(#[values(1, 2, 3)] provider: usize) {
    use uqa_core::Value;
    use uqa_engine::Engine;
    let directory = tempfile::tempdir().unwrap();
    let first = crate::open_test_provider(provider, &directory.path().join("source"));
    let second = first.new_session().unwrap();
    let run = |db: &Engine, sql: &str| {
        db.sql(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error:?}"))
    };
    for db in [&first, &second] {
        run(db, "SET search_path=ag_catalog,public");
    }
    // The second graph allocates public IDs already occupied in storage.
    for name in ["first_graph", "second_graph"] {
        run(
            &first,
            &format!("SELECT create_graph('{name}');SELECT create_vlabel('{name}','Item')"),
        );
        let insert = |db: &Engine, k: i32, expected| {
            let row=run(db,&format!("SELECT * FROM cypher('{name}', $$ CREATE (n:Item {{k:{k}}}) RETURN id(n) $$) AS t(v agtype)"));
            assert_eq!(
                row.rows[0]["v"],
                Value::Str(uqa_graph::make_graphid(3, expected).unwrap().to_string())
            );
        };
        insert(&first, 0, 1);
        for (offset, end) in [(0, "ROLLBACK"), (3, "COMMIT")] {
            run(&first, "BEGIN");
            run(&second, "BEGIN");
            insert(&first, 1, offset + 2);
            insert(&second, 2, offset + 3);
            run(&second, "COMMIT");
            run(&first, end);
            insert(&first, 3, offset + 4);
        }
        let rows = run(
            &first,
            &format!(r#"SELECT id,properties FROM {name}."Item" ORDER BY id"#),
        )
        .rows;
        let expected = [(1, 0), (3, 2), (4, 3), (5, 1), (6, 2), (7, 3)];
        assert_eq!(rows.len(), expected.len());
        for (row, (entry, k)) in rows.iter().zip(expected) {
            let id = i64::try_from(uqa_graph::make_graphid(3, entry).unwrap()).unwrap();
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["properties"], Value::Str(format!(r#"{{"k": {k}}}"#)));
        }
    }
}
