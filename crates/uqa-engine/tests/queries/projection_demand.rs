//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected function identities and consumer demand against independent `PostgreSQL` observations.

use uqa_engine::Engine;

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn complete_results_preserve_postgresql_error_and_effect_order(#[case] provider: usize) {
    // Independent Docker PostgreSQL 18.4: forward rows produce 22003, reversed rows produce 22012, and interleaved nextval calls return 2 then 4.
    let directory = tempfile::tempdir().unwrap();
    let engine = open(provider, &directory.path().join("complete-batch-order.db"));
    for suffix in ["", " LIMIT 2"] {
        let error = engine
            .sql(
                &format!("SELECT 9223372036854775807::bigint + x::bigint FROM (VALUES (1),(0)) v(x) WHERE 10/x > 0{suffix}"),
                &[],
            )
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("22003"), "{error}");
    }
    let error = engine.sql("SELECT 9223372036854775807::bigint + x::bigint FROM (VALUES (0),(1)) v(x) WHERE 10/x > 0", &[]).unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"), "{error}");
    engine
        .sql("CREATE SEQUENCE complete_batch_effect", &[])
        .unwrap();
    let result = engine.sql("SELECT nextval('complete_batch_effect') AS value FROM (VALUES (1),(2)) v(x) WHERE nextval('complete_batch_effect') > 0", &[]).unwrap();
    assert_eq!(
        result
            .rows
            .iter()
            .map(|row| row["value"].clone())
            .collect::<Vec<_>>(),
        vec![uqa_core::Value::Int(2), uqa_core::Value::Int(4)]
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn materialized_prefix_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("materialized-prefix.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/materialized_prefix_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version" | "sequence" | "view"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 57);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn consumer_evaluation_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("consumer-evaluation.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/projection_consumer_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version" | "table" | "rows" | "sequence" | "view"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 47);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn bounded_effects_match_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bounded-effects.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/bounded_consumer_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| !matches!(case["id"].as_str().unwrap(), "version" | "sequence"));
    assert_eq!(restored["cases"].as_array().unwrap().len(), 48);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn empty_derived_scope_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("empty-derived-scope.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/empty_derived_scope_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| !matches!(case["id"].as_str().unwrap(), "version" | "create_view"));
    assert_eq!(restored["cases"].as_array().unwrap().len(), 27);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn relation_presence_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("relation-presence.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/relation_presence_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version" | "create_empty" | "insert_empty" | "create_view"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 29);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn window_record_scope_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("window-record-scope.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/window_record_scope_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| !matches!(case["id"].as_str().unwrap(), "version" | "create_view"));
    assert_eq!(restored["cases"].as_array().unwrap().len(), 18);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn row_star_expansion_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("row-star-expansion.db");
    let engine = open(provider, &path);
    let transcript = include_str!("../../../../tests/parity/pg18/row_star_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    let cases = restored["cases"].as_array_mut().unwrap();
    for setup in ["version", "create_view"] {
        let position = cases.iter().position(|case| case["id"] == setup).unwrap();
        cases.remove(position);
    }
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn scalar_predicate_capture_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("scalar-predicate-capture.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/scalar_predicate_capture_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version" | "distinct_capture_sequence" | "create_view"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 61);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn ordered_field_capture_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ordered-field-capture.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/ordered_field_capture_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| case["id"] != "version");
    assert_eq!(restored["cases"].as_array().unwrap().len(), 28);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn shadowed_column_diagnostics_match_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shadowed-column.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/shadowed_column_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| !matches!(case["id"].as_str().unwrap(), "version"));
    assert_eq!(restored["cases"].as_array().unwrap().len(), 13);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn correlated_input_capture_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("correlated-capture.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/correlated_capture_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| !matches!(case["id"].as_str().unwrap(), "version" | "create_view"));
    assert_eq!(restored["cases"].as_array().unwrap().len(), 24);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn derived_input_capture_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("derived-capture.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/derived_capture_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| !matches!(case["id"].as_str().unwrap(), "version" | "create_view"));
    assert_eq!(restored["cases"].as_array().unwrap().len(), 15);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn derived_query_pullup_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("derived-pullup.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/derived_pullup_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version" | "sequence" | "stored_view" | "nullable_sequence"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 21);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[test]
fn explaining_derived_filters_keeps_output_effects_at_execution() {
    let engine = Engine::new();
    engine.sql("CREATE SEQUENCE explain_effect", &[]).unwrap();
    engine.sql("CREATE VIEW explain_derived AS SELECT x AS k,nextval('explain_effect') AS z FROM (VALUES(0),(2)) v(x)", &[]).unwrap();
    for sql in [
        "SELECT * FROM (SELECT x AS k,nextval('explain_effect') AS z FROM (VALUES(0),(2)) v(x)) s WHERE k>0",
        "SELECT * FROM explain_derived s(j) WHERE j>0",
        "WITH q AS NOT MATERIALIZED (SELECT x AS k,10/x AS z FROM (VALUES(0),(2)) v(x)) SELECT * FROM q WHERE k>0",
    ] {
        engine.sql("SELECT setval('explain_effect',1,false)", &[]).unwrap();
        engine.sql(&format!("EXPLAIN (FORMAT JSON) {sql}"), &[]).unwrap();
        assert_eq!(engine.sql("SELECT is_called FROM explain_effect", &[]).unwrap().rows[0]["is_called"], uqa_core::Value::Bool(false));
        let result = engine.sql(&format!("EXPLAIN (ANALYZE, FORMAT JSON) {sql}"), &[]).unwrap();
        let uqa_core::Value::Json(payload) = &result.rows[0]["QUERY PLAN"] else {
            panic!("JSON plan");
        };
        let plan: serde_json::Value = serde_json::from_str(payload).unwrap();
        assert_eq!(plan[0]["Plan"]["Actual Rows"], 1, "{sql}: {plan}");
        let expected = if sql.starts_with("WITH") { 1 } else { 2 };
        assert_eq!(engine.sql("SELECT nextval('explain_effect') AS n", &[]).unwrap().rows[0]["n"], uqa_core::Value::Int(expected));
    }
}

fn open(provider: usize, path: &std::path::Path) -> Engine {
    match provider {
        0 => Engine::new(),
        1 => Engine::open(path).unwrap(),
        2 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(path).unwrap(),
        ))
        .unwrap(),
        3 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_redb::RedbStorage::open(path).unwrap(),
        ))
        .unwrap(),
        _ => unreachable!(),
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn function_star_identity_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("function-star.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/function_star_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version" | "schema" | "routine" | "one_argument_routine"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 24);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn union_output_demand_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("union-demand.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/union_output_demand_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    engine
        .sql("SELECT setval('union_demand_probe.effects',1,false)", &[])
        .unwrap();
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        !matches!(
            case["id"].as_str().unwrap(),
            "version"
                | "schema"
                | "sequence"
                | "effect_schema"
                | "effect_stable_function"
                | "effect_volatile_function"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 50);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn join_output_demand_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = open(provider, &directory.path().join("join-demand.db"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/join_output_demand_oracle.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn original_output_demand_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = open(
        provider,
        &directory.path().join("original-output-demand.db"),
    );
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/projection_output_oracle.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn derived_predicate_order_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("derived-predicates.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/derived_predicate_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        matches!(
            case["id"].as_str().unwrap(),
            "view_output"
                | "view_alias_tail"
                | "stored_read"
                | "stored_lateral_read"
                | "volatile_view_reset"
                | "volatile_view_read"
                | "volatile_view_effects"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 7);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn cte_definition_scopes_match_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cte-definition-scopes.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/cte_definition_scope_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut restored: serde_json::Value = serde_json::from_str(transcript).unwrap();
    restored["cases"].as_array_mut().unwrap().retain(|case| {
        matches!(
            case["id"].as_str().unwrap(),
            "view_read"
                | "routine_read"
                | "catalog_same_name"
                | "different_types"
                | "column_aliases"
                | "quoted_names"
                | "definition_chain"
                | "repeated_not_materialized"
                | "recursive_self"
                | "recursive_forward"
                | "unused_enclosing_output"
        )
    });
    assert_eq!(restored["cases"].as_array().unwrap().len(), 11);
    crate::pg18_oracle::verify(&engine, &restored.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn grouping_output_demand_matches_postgresql_and_reopen(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("grouping-output-demand.db");
    let engine = open(provider, &path);
    let transcript =
        include_str!("../../../../tests/parity/pg18/grouping_output_demand_oracle.expected.json");
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    crate::pg18_oracle::verify(&engine, transcript);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn ordered_pages_stop_at_qualifying_rows_and_preserve_key_ties(#[case] provider: usize) {
    use uqa_core::Value;
    use uqa_engine::SQLParam;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pages.db");
    let mut engine = open(provider, &path);
    engine.sql("CREATE TABLE pages (id text NOT NULL, scope text NOT NULL, body text NOT NULL, PRIMARY KEY(id,scope));
        INSERT INTO pages SELECT md5('id'||g), 'summary', repeat('s',8192) FROM generate_series(1,64) g;
        INSERT INTO pages SELECT md5('id'||g), 'detail', repeat('d',8192) FROM generate_series(1,64) g;
        ANALYZE pages", &[]).unwrap();
    if provider != 0 {
        drop(engine);
        engine = open(provider, &path);
    }
    let expected = engine
        .sql(
            "SELECT id FROM pages WHERE scope = 'detail' ORDER BY id",
            &[],
        )
        .unwrap()
        .rows;
    assert_eq!(expected.len(), 64);
    let key = |i: usize| SQLParam::scalar(expected[i]["id"].clone());
    let params = [key(7), key(25), SQLParam::scalar(Value::Int(3))];
    for (sql, params) in [
        ("SELECT id, md5(body) FROM pages WHERE id > '' ORDER BY id LIMIT 3", &[][..]),
        ("SELECT id AS k, body FROM pages WHERE scope='detail' AND id > $1 AND id <= $2 ORDER BY k LIMIT $3", &params[..]),
        ("SELECT p.id, md5(p.body) FROM pages p WHERE p.id > $1 ORDER BY 1 DESC LIMIT 3", &params[..1]),
        ("SELECT body FROM pages ORDER BY id LIMIT 3", &[][..]),
    ] {
        let result = engine.sql(&format!("EXPLAIN ANALYZE {sql}"), params).unwrap();
        let plan = result.rows.iter().filter_map(|row| match &row["QUERY PLAN"] {
            Value::Str(value) => Some(value.as_str()),
            _ => None,
        }).collect::<Vec<_>>().join("\n");
        assert!(plan.contains("Index Scan") && !plan.contains("->  Sort"), "{sql}\n{plan}");
        let scan = plan.split_once("Relation Scan").unwrap_or_else(|| panic!("{plan}")).1;
        assert_eq!(scan.split_whitespace().next(), Some("actual_rows=3.00"), "{sql}\n{plan}");
    }
    let rows = engine.sql("SELECT id FROM pages WHERE scope='detail' AND id > $1 AND id <= $2 ORDER BY id OFFSET 2 LIMIT $3", &params).unwrap().rows;
    assert_eq!(rows, expected[10..13]);
    let rows = engine
        .sql(
            "SELECT id FROM pages WHERE id > $1 ORDER BY id DESC FETCH FIRST 3 ROWS WITH TIES",
            &params[..1],
        )
        .unwrap()
        .rows;
    assert_eq!(
        rows,
        [
            expected[63].clone(),
            expected[63].clone(),
            expected[62].clone(),
            expected[62].clone()
        ]
    );
    let rows = engine
        .sql(
            "SELECT id FROM pages WHERE id > $1 AND id <= $2 ORDER BY id LIMIT $3",
            &[key(24), key(25), params[2].clone()],
        )
        .unwrap()
        .rows;
    assert_eq!(rows, [expected[25].clone(), expected[25].clone()]);
}

#[test]
fn sort_inputs_and_output_evaluation_follow_postgresql_demand() {
    use uqa_core::Value;
    let engine = Engine::new();
    engine.sql("CREATE SEQUENCE ordered_effect; CREATE TABLE unordered_rows (x int); INSERT INTO unordered_rows VALUES (4),(3),(2),(1)", &[]).unwrap();
    for (query, expected, calls) in [
        ("SELECT x, nextval('ordered_effect') AS k FROM unordered_rows ORDER BY x OFFSET 1 LIMIT 2", vec![(2,2),(3,3)], 3),
        ("SELECT x, nextval('ordered_effect') AS k FROM unordered_rows ORDER BY 2 DESC LIMIT 1", vec![(1,7)], 7),
        ("SELECT x, nextval('ordered_effect') AS k FROM unordered_rows ORDER BY x FETCH FIRST 1 ROW WITH TIES", vec![(1,8)], 9),
        ("SELECT x, nextval('ordered_effect') AS k FROM unordered_rows GROUP BY x ORDER BY x LIMIT 1", vec![(1,10)], 10),
        ("SELECT x, nextval('ordered_effect') AS k, row_number() OVER (ORDER BY x) FROM unordered_rows ORDER BY x DESC LIMIT 1", vec![(4,11)], 11),
        ("SELECT x, nextval('ordered_effect') AS k FROM unordered_rows ORDER BY x LIMIT 0", vec![], 11),
    ] {
        let result = engine.sql(query, &[]).unwrap();
        assert_eq!(result.rows.len(), expected.len(), "{query}");
        for (row, (x, k)) in result.rows.iter().zip(expected) {
            assert_eq!(row["x"], Value::Int(x), "{query}");
            assert_eq!(row["k"], Value::Int(k), "{query}");
        }
        let count = engine.sql("SELECT currval('ordered_effect') AS n", &[]).unwrap().rows;
        assert_eq!(count[0]["n"], Value::Int(calls), "{query}");
    }
    engine.sql("CREATE FUNCTION slow_ratio(x integer) RETURNS integer LANGUAGE plpgsql STABLE COST 100 AS $$ BEGIN RETURN 8/(x-4); END $$", &[]).unwrap();
    let ratios = engine
        .sql(
            "SELECT x, slow_ratio(x) AS ratio FROM unordered_rows ORDER BY x LIMIT 2",
            &[],
        )
        .unwrap();
    assert_eq!(ratios.rows[0]["ratio"], Value::Int(-2));
    assert_eq!(ratios.rows[1]["ratio"], Value::Int(-4));
    let error = engine
        .sql(
            "SELECT x, 8/(x-4) FROM unordered_rows ORDER BY x LIMIT 2",
            &[],
        )
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("22012"));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn ordered_cursor_evaluates_stable_targets_at_the_postgresql_scan_or_sort_boundary(
    #[case] provider: usize,
) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = open(provider, &directory.path().join("ordered-cursor.db"));
    engine
        .sql(
            "CREATE TABLE demand_rows (id int PRIMARY KEY, title text NOT NULL);
         INSERT INTO demand_rows VALUES (4, 'd'), (2, 'b'), (1, 'a'), (3, 'c')",
            &[],
        )
        .unwrap();
    engine.sql("BEGIN", &[]).unwrap();
    for sql in [
        "DECLARE by_key SCROLL CURSOR FOR SELECT id, title, current_setting('TimeZone') AS zone FROM demand_rows ORDER BY id",
        "DECLARE by_expression SCROLL CURSOR FOR SELECT id, title, current_setting('TimeZone') AS zone FROM demand_rows ORDER BY id + 1",
        "DECLARE reversed NO SCROLL CURSOR FOR SELECT id, title, current_setting('TimeZone') AS zone FROM demand_rows WHERE id < 4 ORDER BY id DESC LIMIT 3",
        "SET LOCAL TimeZone = 'America/New_York'",
    ] {
        engine.sql(sql, &[]).unwrap();
    }
    // PostgreSQL 18 sorts the expression once. A scan projects each row again when a later fetch reaches it.
    let fetch = |sql: &str, keys: &[i64], zone: &str| {
        let rows = engine.sql(sql, &[]).unwrap().rows;
        assert_eq!(rows.len(), keys.len(), "{sql}");
        for (row, key) in rows.iter().zip(keys) {
            assert_eq!(row["id"], Value::Int(*key), "{sql}");
            assert_eq!(row["zone"], Value::Str(zone.into()), "{sql}");
        }
    };
    fetch("FETCH FORWARD 2 FROM by_key", &[1, 2], "America/New_York");
    fetch(
        "FETCH FORWARD 2 FROM by_expression",
        &[1, 2],
        "America/New_York",
    );
    fetch("FETCH FORWARD 1 FROM reversed", &[3], "America/New_York");
    engine.sql("SET LOCAL TimeZone = 'UTC'", &[]).unwrap();
    fetch("FETCH FORWARD 1 FROM by_key", &[3], "UTC");
    fetch("FETCH BACKWARD 1 FROM by_key", &[2], "UTC");
    fetch(
        "FETCH FORWARD 1 FROM by_expression",
        &[3],
        "America/New_York",
    );
    fetch(
        "FETCH BACKWARD 1 FROM by_expression",
        &[2],
        "America/New_York",
    );
    fetch("FETCH FORWARD 1 FROM reversed", &[2], "UTC");
    engine.sql("ROLLBACK", &[]).unwrap();
}
