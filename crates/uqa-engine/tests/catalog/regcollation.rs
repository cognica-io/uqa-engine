//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independent `PostgreSQL` OID alias input, diagnostics, parameter metadata and persistence.

use std::path::Path;
use std::sync::Arc;
use uqa_engine::Engine;

#[path = "regcollation/values.rs"]
mod values;

#[path = "regcollation/declarations.rs"]
mod declarations;

#[path = "regcollation/routines.rs"]
mod routines;

#[path = "regcollation/query_records.rs"]
mod query_records;

#[rstest::rstest]
fn collation_catalog_matches_postgresql(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_catalog_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn custom_collations_match_postgresql(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_ddl_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn collation_text_hashes_match_postgresql(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_text_hash_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn unicode_set_rules_preserve_postgresql_hashes_and_order(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_unicode_sets_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn distinct_aggregate_arguments_use_their_bound_collations(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_distinct_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn unique_writes_use_each_index_key_collation(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("indexed-writes"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!(
            "../../../../tests/parity/pg18/collation_index_enforcement_oracle.expected.json"
        ),
    );
}

#[rstest::rstest]
fn foreign_keys_use_the_referenced_collation(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_foreign_key_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn hash_joins_use_the_equality_operators_collation(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_join_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn index_builds_compare_each_declared_key(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_index_build_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn grouping_keys_use_the_bound_expression_collations(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_group_keys_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn range_keys_use_subtype_and_record_field_collations(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/collation_range_keys_oracle.expected.json"),
    );
}

#[rstest::rstest]
fn custom_collations_drive_pattern_calls_and_predicates(#[values(0, 1, 2, 3)] provider: usize) {
    use uqa_core::Value;

    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    engine
        .sql(
            "CREATE COLLATION pattern_tr (provider=icu, locale='tr');
             CREATE COLLATION pattern_ci (provider=icu, locale='und-u-ks-level1', deterministic=false)",
            &[],
        )
        .unwrap();
    let result = engine
        .sql(
            "SELECT lower('I' COLLATE pattern_tr) AS lower_i, upper('i' COLLATE pattern_tr) AS upper_i,
                    'I' ILIKE ('ı' COLLATE pattern_tr) AS dotless, 'I' ILIKE ('i' COLLATE pattern_tr) AS dotted,
                    starts_with('abc' COLLATE pattern_tr, 'A') AS upper_prefix, 'abc' COLLATE pattern_tr ^@ 'ab' AS prefix,
                    'straße' LIKE ('STRASSE' COLLATE pattern_ci) AS expansion, starts_with(NULL::text COLLATE pattern_ci, '') AS strict,
                    'A'::char(3) COLLATE pattern_ci LIKE 'a' AS padded_short, 'A'::char(3) COLLATE pattern_ci LIKE 'a__' AS padded_wildcards,
                    'A'::char(3) COLLATE pattern_ci LIKE 'a  ' AS padded_literal, 'a' LIKE ('A'::char(3) COLLATE pattern_ci) AS cast_pattern,
                    'a  ' LIKE ('A'::char(3) COLLATE pattern_ci) AS longer_source",
            &[],
        )
        .unwrap();
    let row = &result.rows[0];
    assert_eq!(row["lower_i"], Value::Str("ı".into()));
    assert_eq!(row["upper_i"], Value::Str("İ".into()));
    assert_eq!(row["dotless"], Value::Bool(true));
    assert_eq!(row["dotted"], Value::Bool(false));
    assert_eq!(row["upper_prefix"], Value::Bool(false));
    assert_eq!(row["prefix"], Value::Bool(true));
    assert_eq!(row["expansion"], Value::Bool(true));
    assert_eq!(row["strict"], Value::Null);
    assert_eq!(row["padded_short"], Value::Bool(false));
    assert_eq!(row["padded_wildcards"], Value::Bool(true));
    assert_eq!(row["padded_literal"], Value::Bool(true));
    assert_eq!(row["cast_pattern"], Value::Bool(true));
    assert_eq!(row["longer_source"], Value::Bool(false));

    let found = engine
        .sql(
            "SELECT v FROM (VALUES (1,'Straße'), (2,'STRASSE'), (3,'Other')) AS q(id,v)
             WHERE (v COLLATE pattern_ci) LIKE 'stras%' ORDER BY id",
            &[],
        )
        .unwrap();
    assert_eq!(found.rows.len(), 1);
    assert_eq!(found.rows[0]["v"], Value::Str("STRASSE".into()));
    let error = engine
        .sql("SELECT 'x' ^@ ('' COLLATE pattern_ci)", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("0A000"));
    assert_eq!(
        error.primary().to_string(),
        "nondeterministic collations are not supported for substring searches"
    );
}

#[rstest::rstest]
fn declared_regex_collations_match_postgresql(#[values(0, 1, 2, 3)] provider: usize) {
    use uqa_core::Value;
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("source"));
    engine
        .sql(
            r#"CREATE COLLATION rx_c FROM pg_catalog."C";
        CREATE COLLATION rx_icu (provider=icu, locale='tr');
        CREATE COLLATION rx_ci (provider=icu, locale='und-u-ks-level2', deterministic=false)"#,
            &[],
        )
        .unwrap();
    let result = engine.sql("SELECT regexp_like('é' COLLATE rx_c, '[[:alpha:]]') AS c_alpha,
        '٢' COLLATE rx_icu ~ '[[:digit:]]' AS icu_digit,
        'I' COLLATE rx_icu ~* 'ı' AS mapped, substring('é2' COLLATE rx_icu FROM '([[:alpha:]])') AS captured,
        regexp_replace('é2' COLLATE rx_icu, '[[:alpha:]]', 'X') AS replaced,
        regexp_like(NULL::text COLLATE rx_ci, '(') AS strict", &[]).unwrap();
    let row = &result.rows[0];
    assert_eq!(row["c_alpha"], Value::Bool(false));
    assert_eq!(row["icu_digit"], Value::Bool(true));
    assert_eq!(row["mapped"], Value::Bool(true));
    assert_eq!(row["captured"], Value::Str("é".into()));
    assert_eq!(row["replaced"], Value::Str("X2".into()));
    assert_eq!(row["strict"], Value::Null);
    let found = engine
        .sql(
            "SELECT count(*) AS n FROM regexp_matches('é 2' COLLATE rx_icu, '([[:alpha:]])', 'g')",
            &[],
        )
        .unwrap();
    assert_eq!(found.rows[0]["n"], Value::Int(1));
    let split = engine.sql("SELECT part FROM regexp_split_to_table('1é2' COLLATE rx_icu, '[[:alpha:]]') AS m(part)", &[]).unwrap();
    assert_eq!(
        split
            .rows
            .iter()
            .map(|row| &row["part"])
            .collect::<Vec<_>>(),
        [&Value::Str("1".into()), &Value::Str("2".into())]
    );
    for sql in [
        "SELECT 'a' COLLATE rx_ci ~ '('",
        "SELECT * FROM regexp_matches('é' COLLATE rx_ci, '(')",
        "SELECT * FROM regexp_split_to_table('é' COLLATE rx_ci, '(')",
    ] {
        let error = engine.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("0A000"), "{sql}");
        assert_eq!(
            error.primary().to_string(),
            "nondeterministic collations are not supported for regular expressions"
        );
    }
    let error = engine
        .sql("SELECT regexp_like('a' COLLATE rx_ci, '(', 'z')", &[])
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("22023"));
}

#[rstest::rstest]
fn native_comparisons_follow_the_declared_type(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let engine = crate::open_test_provider(provider, &directory.path().join("comparisons"));
    crate::pg18_oracle::verify(
        &engine,
        include_str!("../../../../tests/parity/pg18/noncollatable_comparison_oracle.expected.json"),
    );
}

fn open(provider: usize, path: &Path) -> Engine {
    match provider {
        0 => Engine::new(),
        1 => Engine::open(path).unwrap(),
        2 => Engine::from_persistent_provider(Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(path).unwrap(),
        ))
        .unwrap(),
        3 => Engine::from_persistent_provider(Arc::new(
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
fn regcollation_matches_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("regcollation.db");
    let engine = open(provider, &path);
    let reference: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/parity/pg18/regcollation_oracle.expected.json"
    ))
    .unwrap();
    let mut initial = reference.clone();
    initial["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| case["reopen"] != true);
    crate::pg18_oracle::verify(&engine, &initial.to_string());
    let engine = if provider == 0 {
        engine
    } else {
        drop(engine);
        open(provider, &path)
    };
    let mut durable = reference;
    durable["cases"]
        .as_array_mut()
        .unwrap()
        .retain(|case| case["reopen"] == true);
    crate::pg18_oracle::verify(&engine, &durable.to_string());
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn row_comparisons_retain_selected_collations(
    #[case] provider: usize,
    #[values(
        include_str!("../../../../tests/parity/pg18/collation_distinct_outputs.expected.json"),
        include_str!("../../../../tests/parity/pg18/collation_window_set_keys.expected.json"),
        include_str!("../../../../tests/parity/pg18/collation_set_operands.expected.json"),
        include_str!("../../../../tests/parity/pg18/collation_conflict_names.expected.json"),
    )]
    transcript: &str,
) {
    crate::verify_with_reopen(provider, transcript, crate::reopen_at_marker());
}
