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
