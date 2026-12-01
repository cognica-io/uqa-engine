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
    let advance = |position| {
        engine
            .graph_with_mut("wrap_check", |graph| {
                let mut registry = graph.label_registry("wrap_check")?;
                registry.next_label_id = position;
                graph.import_label_registry("wrap_check", &registry)
            })
            .unwrap()
            .unwrap();
    };
    let scalar = |sql: &str| engine.sql(sql, &[]).unwrap().rows[0]["v"].clone();
    advance(32_767);
    for (label, expected) in [
        ("At32767", 32_767),
        ("At32768", 32_768),
        ("At65535", 65_535),
        ("AfterWrap", 3),
    ] {
        if expected == 65_535 {
            advance(65_535);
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
