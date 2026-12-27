//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use uqa_engine::Engine;

#[path = "collation_case_mapping/legacy.rs"]
mod legacy;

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
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn compound_join_observes_collation_and_null_keys_in_order(#[case] provider: usize) {
    let dir = tempfile::tempdir().unwrap();
    let engine = open(provider, &dir.path().join("join.db"));
    for sql in [
        r#"CREATE TABLE l(k text COLLATE "C", p integer)"#,
        r#"CREATE TABLE r(k text COLLATE "POSIX", p integer)"#,
        "INSERT INTO l SELECT 's', NULL FROM generate_series(1, 512)",
        "INSERT INTO r SELECT 's', NULL FROM generate_series(1, 512)",
    ] {
        engine.sql(sql, &[]).unwrap();
    }
    let count = |on: &str| engine.sql(&format!("SELECT count(*) AS n FROM l JOIN r ON {on}"), &[]);
    assert_eq!(
        count("l.k = r.k AND l.p = r.p").unwrap_err().sqlstate(),
        Some("42P22")
    );
    let rows = count("l.p = r.p AND l.k = r.k").unwrap().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["n"], uqa_core::Value::Int(0));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn collation_case_mapping_matches_postgresql_and_reopen(#[case] provider: usize) {
    verify_collations(
        provider,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/collation_case_mapping_oracle.expected.json"
        )),
        27,
        |case| {
            matches!(
                case["id"].as_str().unwrap(),
                "columns_upper"
                    | "columns_initcap"
                    | "columns_casefold"
                    | "columns_ilike"
                    | "column_override"
                    | "conflict_lower"
                    | "conflict_ilike"
                    | "nested_calls"
                    | "collation_for"
                    | "view_rows"
                    | "checked_rejects_x"
                    | "checked_rows"
                    | "checked_reopen_probe"
                    | "defaults_after_update"
                    | "defaults_reopen_probe"
                    | "trigger_rows"
                    | "trigger_reopen_probe"
                    | "unique_rows"
                    | "unique_reopen_probe"
                    | "rule_rows"
                    | "rule_reopen_probe"
                    | "call_sql_function"
                    | "call_plpgsql_function"
                    | "domain_collation"
                    | "name_collation"
                    | "updated_row"
                    | "merged_row"
            )
        },
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn expression_contexts_match_postgresql_and_reopen(#[case] provider: usize) {
    verify_collations(
        provider,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/collation_contexts_oracle.expected.json"
        )),
        10,
        |case| case["reopen"] == true,
    );
}

fn verify_collations(
    provider: usize,
    transcript: &str,
    reopened_cases: usize,
    after_reopen: impl FnMut(&serde_json::Value) -> bool,
) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("collations.db");
    let engine = open(provider, &path);
    crate::pg18_oracle::verify(&engine, transcript);
    if provider == 0 {
        return;
    }
    drop(engine);
    let engine = open(provider, &path);
    let mut reference: serde_json::Value = serde_json::from_str(transcript).unwrap();
    let cases = reference["cases"].as_array_mut().unwrap();
    cases.retain(after_reopen);
    assert_eq!(cases.len(), reopened_cases);
    crate::pg18_oracle::verify(&engine, &reference.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn partial_index_predicates_match_postgresql_and_reopen(#[case] provider: usize) {
    verify_collations(
        provider,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/partial_index_arbiter.expected.json"
        )),
        10,
        |case| case["reopen"] == true,
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn explicit_arbiter_collations_match_postgresql_and_reopen(#[case] provider: usize) {
    verify_collations(
        provider,
        include_str!("../../../../tests/parity/pg18/conflict_inference_collations.expected.json"),
        6,
        |case| case["reopen"] == true,
    );
}

#[rstest::rstest]
fn expression_index_arbiters_keep_typed_constants_after_reopen(
    #[values(0, 1, 2, 3)] provider: usize,
) {
    verify_collations(
        provider,
        include_str!("../../../../tests/parity/pg18/expression_arbiter_constants.expected.json"),
        18,
        |case| case["id"].as_str().unwrap().starts_with("reopen_"),
    );
}

#[rstest::rstest]
fn unicode_ordering_matches_postgresql_after_reopen(#[values(0, 1, 2, 3)] provider: usize) {
    verify_collations(
        provider,
        include_str!("../../../../tests/parity/pg18/unicode_ordering.expected.json"),
        30,
        |case| case["id"].as_str().unwrap().starts_with("reopen_"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn dictionary_titles_match_postgresql_in_stored_views(#[case] provider: usize) {
    verify_collations(
        provider,
        include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/parity/pg18/collation_dictionary_words.expected.json"
        )),
        1,
        |case| case["id"] == "reopen",
    );
}
