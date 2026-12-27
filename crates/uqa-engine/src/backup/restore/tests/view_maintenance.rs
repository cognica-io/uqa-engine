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
fn nested_scalar_subqueries_keep_the_outer_binding_across_restores(#[case] provider: Provider) {
    let query = |depth| {
        format!(
            "SELECT {}parent.c0{} AS n FROM root AS parent",
            "(SELECT ".repeat(depth),
            ")".repeat(depth)
        )
    };
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE TABLE root(c0 integer); INSERT INTO root VALUES (1)",
                    &[],
                )
                .unwrap();
            let invalid = format!("SELECT {}1{}", "(SELECT ".repeat(25), ")".repeat(24));
            let error = engine.sql(&invalid, &[]).unwrap_err();
            assert_eq!(error.sqlstate(), Some("42601"));
            assert!(error.to_string().contains("syntax error at end of input"));
            for depth in [15, 16, 24, 64] {
                let result = engine.sql(&query(depth), &[]).unwrap();
                assert_eq!(result.rows[0]["n"], Value::Int(1), "depth {depth}");
            }
            engine
                .sql(&format!("CREATE VIEW nested AS {}", query(24)), &[])
                .unwrap();
        },
        |engine| {
            engine
                .sql("DELETE FROM root; INSERT INTO root VALUES (2)", &[])
                .unwrap();
            engine
                .sql(
                    &format!(
                        "CREATE OR REPLACE VIEW nested AS SELECT -n AS n FROM ({}) AS changed",
                        query(32)
                    ),
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let direct = engine.sql(&query(24), &[]).unwrap();
            let view = engine.sql("SELECT n FROM nested", &[]).unwrap();
            assert_eq!(direct.rows.len(), 1);
            assert_eq!(view.rows.len(), 1);
            (direct.rows[0]["n"].clone(), view.rows[0]["n"].clone())
        },
    );
    assert_eq!(initial, (Value::Int(1), Value::Int(1)));
    assert_eq!(changed, (Value::Int(2), Value::Int(-2)));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_scalar_projection_keeps_its_selected_column_and_collation(#[case] provider: Provider) {
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(r#"CREATE TABLE readings(id integer PRIMARY KEY, label text COLLATE "C", display_label text COLLATE "C");
                INSERT INTO readings VALUES (1, 'Alpha', 'Alpha'), (2, 'Écho', 'Echo'), (3, 'Retire', 'Retire');
                CREATE VIEW selected_labels AS SELECT r.id, (SELECT (SELECT r.label)) AS label FROM readings AS r"#, &[]).unwrap();
        },
        |db| {
            db.sql("UPDATE readings SET display_label = 'Ähre' WHERE id = 2;
                DELETE FROM readings WHERE id = 3;
                INSERT INTO readings VALUES (4, 'New', 'Zulu');
                CREATE OR REPLACE VIEW selected_labels AS SELECT r.id, (SELECT (SELECT r.display_label)) AS label FROM readings AS r", &[]).unwrap();
        },
        |db| {
            db.sql("SELECT id, label, ascii(lower(label)) AS first_code FROM selected_labels ORDER BY id", &[]).unwrap().rows
        },
    );
    for (rows, expected) in [
        (
            original,
            [(1, "Alpha", 97), (2, "Écho", 201), (3, "Retire", 114)],
        ),
        (
            changed,
            [(1, "Alpha", 97), (2, "Ähre", 196), (4, "Zulu", 122)],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, label, code)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["label"], Value::Str(label.into()));
            assert_eq!(row["first_code"], Value::Int(code));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_view_keeps_its_cte_definition(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE TABLE readings(id integer PRIMARY KEY, value integer);
                 INSERT INTO readings VALUES (1, 10), (2, 20), (3, 30);
                 CREATE VIEW visible_readings AS
                 WITH chosen AS MATERIALIZED (SELECT id FROM readings WHERE value >= 20)
                 SELECT id FROM chosen",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "DELETE FROM readings WHERE id = 2;
                 UPDATE readings SET value = 40 WHERE id = 1;
                 INSERT INTO readings VALUES (4, 20);
                 CREATE OR REPLACE VIEW visible_readings AS
                 WITH chosen AS NOT MATERIALIZED (SELECT id FROM readings WHERE value >= 30)
                 SELECT id FROM chosen",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT id FROM visible_readings ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|mut row| row.remove("id").unwrap())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(initial, [Value::Int(2), Value::Int(3)]);
    assert_eq!(changed, [Value::Int(1), Value::Int(3)]);
}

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
fn restored_views_compare_rows_with_subquery_outputs(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE pairs(id integer PRIMARY KEY, a integer, b integer);
                INSERT INTO pairs VALUES (1, 1, 2), (2, 1, NULL), (3, 3, 4);
                CREATE TABLE allowed(a integer, b integer);
                INSERT INTO allowed VALUES (1, 2), (3, NULL);
                CREATE TYPE stored_pair AS (a integer, obsolete text, b integer);
                ALTER TYPE stored_pair DROP ATTRIBUTE obsolete;
                CREATE VIEW preserved_pair AS SELECT ROW(1, 2)::stored_pair NOT IN
                    (SELECT 99, NULL::integer, 2) AS field_match;
                CREATE VIEW compared AS SELECT id, ROW(a, b) = (SELECT 1, 2) AS result,
                    ROW(a, b) IN (SELECT a, b FROM allowed) AS member,
                    ROW(a, b)::stored_pair IN (SELECT a, NULL::integer, b FROM allowed WHERE a <> 3) AS physical_member FROM pairs",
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
                ALTER TYPE stored_pair ADD ATTRIBUTE weight integer;
                CREATE OR REPLACE VIEW compared AS SELECT id, ROW(a, b) <> (SELECT 1, 2) AS result,
                    ROW(a, b) NOT IN (SELECT a, b FROM allowed) AS member,
                    ROW(a, b, 9)::stored_pair NOT IN (SELECT a, NULL::integer, b, 9 FROM allowed WHERE a <> 0) AS physical_member FROM pairs",
                &[],
            )
            .unwrap();
        },
        |db| {
            assert_eq!(
                db.sql("SELECT field_match FROM preserved_pair", &[])
                    .unwrap()
                    .rows[0]["field_match"],
                Value::Bool(true)
            );
            db.sql(
                "SELECT id, result, member, physical_member FROM compared ORDER BY id",
                &[],
            )
            .unwrap()
            .rows
            .into_iter()
            .map(|mut row| {
                (
                    row.remove("id").unwrap(),
                    row.remove("result").unwrap(),
                    row.remove("member").unwrap(),
                    row.remove("physical_member").unwrap(),
                )
            })
            .collect::<Vec<_>>()
        },
    );
    assert_eq!(
        initial,
        [
            (
                Value::Int(1),
                Value::Bool(true),
                Value::Bool(true),
                Value::Null
            ),
            (Value::Int(2), Value::Null, Value::Null, Value::Null),
            (
                Value::Int(3),
                Value::Bool(false),
                Value::Null,
                Value::Bool(false)
            )
        ]
    );
    assert_eq!(
        changed,
        [
            (Value::Int(2), Value::Null, Value::Null, Value::Null),
            (
                Value::Int(3),
                Value::Bool(false),
                Value::Bool(false),
                Value::Null
            ),
            (
                Value::Int(4),
                Value::Bool(true),
                Value::Null,
                Value::Bool(true)
            )
        ]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_quantified_subqueries_keep_view_and_routine_operators(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE limits(a integer, pattern text);
                 INSERT INTO limits VALUES (1, 'a%'), (3, 'b%');
                 CREATE FUNCTION passes(n integer) RETURNS boolean LANGUAGE SQL RETURN n >= ALL (SELECT a FROM limits);
                 CREATE VIEW checked AS SELECT 'beta' LIKE ANY (SELECT pattern FROM limits) AS matched,
                     ROW(2,3) < ANY (SELECT a,a FROM limits) AS ordered, passes(2) AS passed,
                     '[1,3)'::int4range << ANY (SELECT int4range(a, a + 1) FROM limits) AS positioned",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "UPDATE limits SET a = 5, pattern = 'z%' WHERE a = 3;
                 DELETE FROM limits WHERE a = 1;
                 INSERT INTO limits VALUES (-1, 'x%');
                 CREATE OR REPLACE FUNCTION passes(n integer) RETURNS boolean LANGUAGE SQL RETURN n >= ANY (SELECT a FROM limits);
                 CREATE OR REPLACE VIEW checked AS SELECT 'beta' LIKE ALL (SELECT pattern FROM limits) AS matched,
                     ROW(2,3) >= ALL (SELECT a,a FROM limits) AS ordered, passes(2) AS passed,
                     '[1,3)'::int4range &< ALL (SELECT int4range(a, a + 1) FROM limits) AS positioned",
                &[],
            ).unwrap();
        },
        |db| {
            let result = db
                .sql(
                    "SELECT matched, ordered, passed, positioned FROM checked",
                    &[],
                )
                .unwrap();
            ["matched", "ordered", "passed", "positioned"]
                .map(|column| result.rows[0][column].clone())
        },
    );
    assert_eq!(
        initial,
        [
            Value::Bool(true),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true)
        ]
    );
    assert_eq!(
        changed,
        [
            Value::Bool(false),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false)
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
