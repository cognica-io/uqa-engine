//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::postgresql(include_str!("../../../../tests/parity/pg18/sequence_catalog_oracle.expected.json"))]
#[case::apache_age(include_str!("../../../../tests/parity/pg18/age_sequence_catalog_oracle.expected.json"))]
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
