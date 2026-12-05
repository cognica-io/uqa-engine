//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_views_compare_rows_with_subquery_outputs(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE pairs(id integer PRIMARY KEY, a integer, b integer);
                INSERT INTO pairs VALUES (1, 1, 2), (2, 1, NULL), (3, 3, 4);
                CREATE TABLE allowed(a integer, b integer);
                INSERT INTO allowed VALUES (1, 2), (3, NULL);
                CREATE VIEW compared AS SELECT id, ROW(a, b) = (SELECT 1, 2) AS result,
                    ROW(a, b) IN (SELECT a, b FROM allowed) AS member FROM pairs",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE pairs SET a = 1, b = 2 WHERE id = 3;
                DELETE FROM pairs WHERE id = 1;
                INSERT INTO pairs VALUES (4, 0, NULL);
                DELETE FROM allowed WHERE a = 3;
                INSERT INTO allowed VALUES (0, 9);
                CREATE OR REPLACE VIEW compared AS SELECT id, ROW(a, b) <> (SELECT 1, 2) AS result,
                    ROW(a, b) NOT IN (SELECT a, b FROM allowed) AS member FROM pairs",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("SELECT id, result, member FROM compared ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|mut row| {
                    (
                        row.remove("id").unwrap(),
                        row.remove("result").unwrap(),
                        row.remove("member").unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        [
            (Value::Int(1), Value::Bool(true), Value::Bool(true)),
            (Value::Int(2), Value::Null, Value::Null),
            (Value::Int(3), Value::Bool(false), Value::Null)
        ]
    );
    assert_eq!(
        changed,
        [
            (Value::Int(2), Value::Null, Value::Null),
            (Value::Int(3), Value::Bool(false), Value::Bool(false)),
            (Value::Int(4), Value::Bool(true), Value::Null)
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_preserve_view_column_renames_and_materialized_rows(#[case] provider: Provider) {
    #[derive(Debug, PartialEq)]
    struct Observed {
        attributes: Vec<uqa_sql::ResultRow>,
        visible: Vec<uqa_sql::ResultRow>,
        snapshot: Vec<uqa_sql::ResultRow>,
        system_select: Value,
    }
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE SCHEMA retained;
                CREATE TABLE retained.source (n integer);
                INSERT INTO retained.source VALUES (1);
                CREATE VIEW retained.visible AS SELECT n FROM retained.source;
                CREATE MATERIALIZED VIEW retained.snapshot AS SELECT n FROM retained.source;
                CREATE VIEW retained.removed AS SELECT n FROM retained.source;
                CREATE ROLE snapshot_reader;
                GRANT USAGE ON SCHEMA retained TO snapshot_reader;
                GRANT SELECT(n) ON retained.snapshot TO snapshot_reader",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER MATERIALIZED VIEW retained.visible RENAME COLUMN n TO xmin;
                ALTER VIEW retained.snapshot RENAME COLUMN n TO saved;
                INSERT INTO retained.source VALUES (2);
                REFRESH MATERIALIZED VIEW retained.snapshot;
                DROP VIEW retained.removed;
                CREATE VIEW retained.added AS SELECT saved FROM retained.snapshot;
                GRANT SELECT ON retained.snapshot TO snapshot_reader",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine.sql("BEGIN", &[]).unwrap();
            let renamed = engine
                .sql(
                    "ALTER VIEW retained.source RENAME COLUMN n TO previous",
                    &[],
                )
                .unwrap();
            assert_eq!(renamed.command_tag.as_deref(), Some("ALTER VIEW"));
            let values = engine
                .sql(
                    "SELECT previous FROM retained.source ORDER BY previous",
                    &[],
                )
                .unwrap()
                .rows;
            engine.sql("ROLLBACK", &[]).unwrap();
            let columns = engine
                .sql(
                    "SELECT c.relname::text, a.attname::text
                FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace s ON s.oid = c.relnamespace
                JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
                WHERE s.nspname = 'retained' AND a.attnum > 0 AND NOT a.attisdropped
                ORDER BY c.relname, a.attnum",
                    &[],
                )
                .unwrap()
                .rows;
            let snapshot = engine
                .sql("SELECT * FROM retained.snapshot ORDER BY 1", &[])
                .unwrap();
            let visible = engine
                .sql("SELECT * FROM retained.visible ORDER BY 1", &[])
                .unwrap();
            let wrong_kind = engine
                .sql("REFRESH MATERIALIZED VIEW retained.visible", &[])
                .unwrap_err();
            assert_eq!(wrong_kind.sqlstate(), Some("42809"));
            let access = engine.sql("SELECT has_column_privilege('snapshot_reader', 'retained.snapshot', 'ctid', 'SELECT') AS allowed", &[]).unwrap();
            assert_eq!(values.len(), visible.rows.len());
            for (renamed, original) in values.iter().zip(&visible.rows) {
                assert_eq!(renamed["previous"], original[&visible.columns[0]]);
            }
            Observed {
                attributes: columns,
                visible: visible.rows,
                snapshot: snapshot.rows,
                system_select: access.rows[0]["allowed"].clone(),
            }
        },
    );
    assert_eq!(initial.attributes.len(), 4);
    assert_eq!(changed.attributes.len(), 4);
    assert_eq!(initial.system_select, Value::Bool(false));
    assert_eq!(changed.system_select, Value::Bool(true));
    assert_eq!(
        initial.attributes[0]["relname"],
        Value::Str("removed".into())
    );
    assert_eq!(changed.attributes[0]["relname"], Value::Str("added".into()));
    for rows in [&initial.visible, &initial.snapshot] {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["n"], Value::Int(1));
    }
    for (rows, name) in [(&changed.visible, "xmin"), (&changed.snapshot, "saved")] {
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][name], Value::Int(1));
        assert_eq!(rows[1][name], Value::Int(2));
    }
}
