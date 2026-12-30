//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Engine, TempDir};
use uqa_core::Value;

#[test]
fn operator_catalog_matches_postgresql_18() {
    crate::pg18_oracle::verify(
        &Engine::new(),
        include_str!("../../../../tests/parity/pg18/operator_catalog_oracle.expected.json"),
    );
}

#[test]
fn operator_catalog_copy_matches_every_bootstrap_row() {
    crate::catalog::verify_catalog_copy(
        &Engine::new(),
        include_str!("../../../../tests/parity/pg18/operator_catalog_rows.json"),
    );
}

fn index_methods(engine: &Engine) -> Vec<(String, i64, String)> {
    let result = engine
        .sql(
            "SELECT c.relname, c.oid, am.amname FROM pg_class c JOIN pg_am am ON am.oid = c.relam
         WHERE c.relname LIKE 'method_%' ORDER BY c.relname",
            &[],
        )
        .unwrap();
    result
        .rows
        .into_iter()
        .map(|row| {
            let (Value::Str(name), Value::Int(oid), Value::Str(method)) =
                (&row["relname"], &row["oid"], &row["amname"])
            else {
                panic!("catalog identity")
            };
            (name.clone(), *oid, method.clone())
        })
        .collect()
}

fn access_method_lifecycle(provider: usize) {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("methods.db");
    let engine = crate::open_test_provider(provider, &path);
    engine
        .sql(
            "CREATE TABLE method_table (id integer, v vector(2), h vector(2), d vector(2));
         CREATE INDEX method_btree ON method_table (id);
         CREATE INDEX method_ivf ON method_table USING ivf (v);
         CREATE INDEX method_hnsw ON method_table USING hnsw (h);
         CREATE INDEX method_diskann ON method_table USING diskann (d)",
            &[],
        )
        .unwrap();
    let mut expected = index_methods(&engine);
    assert_eq!(
        expected
            .iter()
            .map(|(name, _, method)| (name.as_str(), method.as_str()))
            .collect::<Vec<_>>(),
        [
            ("method_btree", "btree"),
            ("method_diskann", "diskann"),
            ("method_hnsw", "hnsw"),
            ("method_ivf", "ivf"),
            ("method_table", "heap"),
        ]
    );
    engine
        .sql(
            "BEGIN; ALTER INDEX method_diskann RENAME TO method_diskann_renamed",
            &[],
        )
        .unwrap();
    expected[1].0 = "method_diskann_renamed".into();
    assert_eq!(index_methods(&engine), expected);
    engine.sql("ROLLBACK", &[]).unwrap();
    expected[1].0 = "method_diskann".into();
    assert_eq!(index_methods(&engine), expected);
    engine
        .sql(
            "ALTER INDEX method_diskann RENAME TO method_diskann_renamed",
            &[],
        )
        .unwrap();
    expected[1].0 = "method_diskann_renamed".into();
    let engine = if provider == 0 {
        engine
    } else {
        drop(engine);
        crate::open_test_provider(provider, &path)
    };
    assert_eq!(index_methods(&engine), expected);
    engine
        .sql("DROP INDEX method_diskann_renamed", &[])
        .unwrap();
    expected.remove(1);
    assert_eq!(index_methods(&engine), expected);
}

#[test]
fn access_method_lifecycle_memory() {
    access_method_lifecycle(0);
}

#[test]
fn access_method_lifecycle_sqlite_native() {
    access_method_lifecycle(1);
}

#[test]
fn access_method_lifecycle_sqlite_kv() {
    access_method_lifecycle(2);
}

#[test]
fn access_method_lifecycle_redb() {
    access_method_lifecycle(3);
}

#[rstest::rstest]
fn access_method_resolves_classes_before_index_publication(#[values(0, 1, 2, 3)] provider: usize) {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("classes.db");
    let engine = crate::open_test_provider(provider, &path);
    engine
        .sql(
            "CREATE DOMAIN text_key AS text;
         CREATE TABLE method_classes (id integer, body text, d text_key, payload json)",
            &[],
        )
        .unwrap();
    let original = index_methods(&engine);
    for (method, key, ty) in [
        ("gist", "body", "text"),
        ("gist", "d", "text_key"),
        ("spgist", "id", "integer"),
        ("brin", "payload", "json"),
        ("hash", "payload", "json"),
        ("gist", "lower(body)", "text"),
    ] {
        let sql = format!("CREATE INDEX method_invalid ON method_classes USING {method} ({key})");
        let error = engine.sql(&sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42704"), "{sql} {error}");
        assert_eq!(
            error.to_string(),
            format!("data type {ty} has no default operator class for access method \"{method}\""),
            "{sql}"
        );
        assert_eq!(error.hint(), Some("You must specify an operator class for the index or define a default operator class for the data type."));
    }
    for (class, state, message) in [
        (
            "pg_catalog.range_ops",
            "42804",
            "operator class \"pg_catalog.range_ops\" does not accept data type text",
        ),
        (
            "missing_ops",
            "42704",
            "operator class \"missing_ops\" does not exist for access method \"gist\"",
        ),
    ] {
        let sql =
            format!("CREATE INDEX method_invalid ON method_classes USING gist (body {class})");
        let error = engine.sql(&sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some(state), "{sql} {error}");
        assert_eq!(error.to_string(), message);
    }
    assert_eq!(index_methods(&engine), original);
}
