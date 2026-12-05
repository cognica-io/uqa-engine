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
fn restored_view_evaluates_packed_bit_operators(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE TABLE bit_inputs(id integer PRIMARY KEY, bits bit varying, amount integer);
                     INSERT INTO bit_inputs VALUES (1,B'101',1),(2,B'111100000',-2),(3,B'1',0);
                     CREATE VIEW shifted_bits AS
                     SELECT id, ~bits AS inverted, bits << amount AS moved FROM bit_inputs",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "UPDATE bit_inputs SET bits=B'010011110', amount=2 WHERE id=1;
                     DELETE FROM bit_inputs WHERE id=3;
                     INSERT INTO bit_inputs VALUES (4,B'',2147483647)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let rows = engine
                .sql(
                    "SELECT inverted::text || '/' || moved::text AS result
                     FROM shifted_bits ORDER BY id",
                    &[],
                )
                .unwrap()
                .rows;
            rows.into_iter()
                .map(|mut row| row.remove("result").unwrap())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        ["010/010", "000011111/001111000", "0/1"].map(|v| Value::Str(v.into()))
    );
    assert_eq!(
        changed,
        ["101100001/001111000", "000011111/001111000", "/"].map(|v| Value::Str(v.into()))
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
