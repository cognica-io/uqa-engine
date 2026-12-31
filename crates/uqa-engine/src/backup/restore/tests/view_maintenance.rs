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
fn restored_values_sources_keep_their_query_clauses(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE VIEW chosen AS SELECT id FROM (VALUES (3), (1), (2) ORDER BY 1 LIMIT 1) AS v(id);
                 CREATE VIEW stable_choice AS SELECT id FROM (VALUES (8), (7) ORDER BY 1 DESC LIMIT 1) AS v(id);
                 CREATE VIEW removed_choice AS SELECT * FROM stable_choice",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "DROP VIEW removed_choice;
                 CREATE OR REPLACE VIEW chosen AS SELECT id FROM (VALUES (3), (1), (2) ORDER BY 1 LIMIT 1 OFFSET 1) AS v(id)",
                &[],
            ).unwrap();
        },
        |db| {
            let read = |query: &str| {
                let rows = db.sql(query, &[]).unwrap().rows;
                assert_eq!(rows.len(), 1);
                rows[0]["id"].clone()
            };
            let removed = db.sql("SELECT id FROM removed_choice", &[]);
            let present = match removed {
                Ok(result) => {
                    assert_eq!(result.rows[0]["id"], Value::Int(8));
                    true
                }
                Err(error) => {
                    assert_eq!(error.sqlstate(), Some("42P01"));
                    false
                }
            };
            (
                read("SELECT id FROM chosen"),
                read("SELECT id FROM stable_choice"),
                present,
            )
        },
    );
    assert_eq!(initial, (Value::Int(1), Value::Int(8), true));
    assert_eq!(changed, (Value::Int(2), Value::Int(8), false));
}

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
fn restored_update_rules_use_the_selected_view_columns(#[case] provider: Provider) {
    let (original, replaced) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE readings(id integer PRIMARY KEY, value_a integer, value_b integer);
                 INSERT INTO readings VALUES (1,10,100),(2,20,200),(3,30,300);
                 CREATE VIEW editable_readings AS SELECT id AS k, value_a AS reading FROM readings;
                 CREATE TABLE updates(k integer, was integer, now_value integer);
                 CREATE RULE record_update AS ON UPDATE TO editable_readings DO ALSO
                    INSERT INTO updates VALUES (OLD.k, OLD.reading, NEW.reading)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE readings SET value_b=110 WHERE id=1;
                 DELETE FROM readings WHERE id=2;
                 INSERT INTO readings VALUES (4,40,400);
                 CREATE OR REPLACE VIEW editable_readings AS SELECT id AS k, value_b AS reading FROM readings",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql("BEGIN", &[]).unwrap();
            db.sql("UPDATE editable_readings SET reading=reading+1", &[])
                .unwrap();
            let result = db
                .sql(
                    "SELECT k, was, now_value, value_a, value_b
                     FROM updates JOIN readings ON k=id ORDER BY k",
                    &[],
                )
                .unwrap();
            db.sql("ROLLBACK", &[]).unwrap();
            assert!(db
                .sql("SELECT k FROM updates", &[])
                .unwrap()
                .rows
                .is_empty());
            result
                .rows
                .iter()
                .map(|row| {
                    ["k", "was", "now_value", "value_a", "value_b"].map(|name| row[name].clone())
                })
                .collect::<Vec<_>>()
        },
    );
    // PostgreSQL 18.4 binds OLD and NEW to the public columns of the current view.
    assert_eq!(
        original,
        [
            [1, 10, 11, 11, 100],
            [2, 20, 21, 21, 200],
            [3, 30, 31, 31, 300]
        ]
        .map(|row| row.map(Value::Int))
    );
    assert_eq!(
        replaced,
        [
            [1, 110, 111, 10, 111],
            [3, 300, 301, 30, 301],
            [4, 400, 401, 40, 401]
        ]
        .map(|row| row.map(Value::Int))
    );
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
fn restored_set_limits_keep_cte_and_table_inputs_separate(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE TABLE page_size(n integer);
                     INSERT INTO page_size VALUES (20);
                     CREATE TABLE settings(k integer PRIMARY KEY, n integer);
                     INSERT INTO settings VALUES (1, 2), (2, 0), (3, 4);
                     CREATE VIEW current_page AS
                     WITH page_size AS (SELECT n FROM settings WHERE k = 1)
                     SELECT 1 AS id UNION ALL SELECT 2 UNION ALL SELECT n FROM settings WHERE k = 3
                     ORDER BY 1 LIMIT (SELECT n FROM page_size)
                     OFFSET (SELECT n FROM settings WHERE k = 2)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "UPDATE settings SET n = 1 WHERE k = 1;
                     DELETE FROM settings WHERE k = 2;
                     INSERT INTO settings VALUES (2, 2)",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT id FROM current_page ORDER BY id", &[])
                .unwrap()
                .rows
                .into_iter()
                .map(|mut row| row.remove("id").unwrap())
                .collect::<Vec<_>>()
        },
    );
    assert_eq!(initial, [Value::Int(1), Value::Int(2)]);
    assert_eq!(changed, [Value::Int(4)]);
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

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_array_subqueries_use_current_rows_and_stored_order(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("CREATE TABLE samples(id int PRIMARY KEY, reading int);
                INSERT INTO samples VALUES (1,10),(2,20),(3,30);
                CREATE TABLE saved_arrays AS SELECT ARRAY(SELECT reading FROM samples ORDER BY id) AS items;
                ALTER TABLE saved_arrays ADD COLUMN removed text[][];
                CREATE VIEW history AS SELECT ARRAY(SELECT reading FROM samples ORDER BY id) AS items;
                CREATE FUNCTION earlier(n int) RETURNS int[] LANGUAGE SQL RETURN ARRAY(SELECT reading FROM samples WHERE id<n ORDER BY id)",&[]).unwrap();
        },
        |engine| {
            engine.sql("UPDATE samples SET reading=40 WHERE id=1;
                DELETE FROM samples WHERE id=2;
                INSERT INTO samples VALUES (4,50);
                ALTER TABLE saved_arrays DROP COLUMN removed;
                ALTER TABLE saved_arrays ALTER COLUMN items TYPE integer[][];
                ALTER TABLE saved_arrays ADD COLUMN copy integer[];
                CREATE OR REPLACE VIEW history AS SELECT ARRAY(SELECT reading FROM samples ORDER BY id DESC) AS items",&[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT items::text AS readings, earlier(4)::text AS prior,
                        earlier(0) AS empty_items, ARRAY[]::integer[] AS typed_empty,
                        ARRAY(SELECT attndims FROM pg_attribute WHERE attrelid='saved_arrays'::regclass AND attnum>0 ORDER BY attnum)::text AS dimensions,
                        ARRAY(SELECT attisdropped FROM pg_attribute WHERE attrelid='saved_arrays'::regclass AND attnum>0 ORDER BY attnum)::text AS dropped
                      FROM history",
                    &[],
                )
                .unwrap()
                .rows
        },
    );
    for (rows, readings, prior, dimensions, dropped) in [
        (initial, "{10,20,30}", "{10,20,30}", "{0,2}", "{f,f}"),
        (changed, "{50,30,40}", "{40,30}", "{2,2,1}", "{f,t,f}"),
    ] {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["readings"], Value::Str(readings.into()));
        let empty = rows[0]["empty_items"].array_view().unwrap();
        let typed = rows[0]["typed_empty"].array_view().unwrap();
        assert!(empty.elements().is_empty());
        assert_eq!(
            empty.element_type_oid(),
            Some(typed.element_type_oid().unwrap())
        );
        assert_eq!(rows[0]["prior"], Value::Str(prior.into()));
        assert_eq!(rows[0]["dimensions"], Value::Str(dimensions.into()));
        assert_eq!(rows[0]["dropped"], Value::Str(dropped.into()));
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_quantified_array_operators_follow_stored_signatures(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE patterns (id integer PRIMARY KEY, terms text[]);
                    INSERT INTO patterns VALUES (1,ARRAY['A%']),(2,ARRAY['z%']),(3,ARRAY['a%',NULL]);
                    CREATE FUNCTION matches_word(x text[]) RETURNS boolean LANGUAGE SQL RETURN 'abc' ILIKE SOME(x);
                    CREATE VIEW checks AS SELECT id, matches_word(terms) AS folded, 'abc' LIKE ANY(terms) AS exact FROM patterns", &[]).unwrap();
        },
        |db| {
            db.sql("UPDATE patterns SET terms=ARRAY['a%','b%'] WHERE id=1;
                    DELETE FROM patterns WHERE id=2;
                    INSERT INTO patterns VALUES (4,ARRAY['z%',NULL]);
                    CREATE OR REPLACE VIEW checks AS SELECT id, matches_word(terms) AS folded, 'abc' LIKE ALL(terms) AS exact FROM patterns", &[]).unwrap();
        },
        |db| {
            db.sql("SELECT id, folded, exact FROM checks ORDER BY id", &[])
                .unwrap()
                .rows
        },
    );
    let t = Value::Bool(true);
    let f = Value::Bool(false);
    let n = Value::Null;
    for (rows, expected) in [
        (initial, [(1, &t, &f), (2, &f, &f), (3, &t, &t)]),
        (changed, [(1, &t, &f), (3, &t, &n), (4, &n, &f)]),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, folded, exact)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(&row["folded"], folded);
            assert_eq!(&row["exact"], exact);
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_text_search_matches_keep_operator_and_configuration_identity(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TEXT SEARCH CONFIGURATION docs (COPY = pg_catalog.simple);
                    CREATE TABLE queries(id int, q tsquery, d tsvector,
                        cfg regconfig DEFAULT 'docs', dict regdictionary DEFAULT 'simple');
                    INSERT INTO queries(id,q,d) VALUES
                        (1,'one <-> two','one:1 two:2'),(2,'missing','absent'),(3,NULL,'unchanged'),
                        (5,to_tsquery('simple', 'a <16384> ''_'' <16384> ''_'' <16384> ''_'' <16383> b'),'a:2 b:1');
                    CREATE FUNCTION match_query(q tsquery, d tsvector) RETURNS boolean
                        LANGUAGE SQL RETURN q @@ ALL(ARRAY[d]);
                    CREATE VIEW hits AS SELECT id,match_query(q,d) AS hit,
                        cfg::text AS config_name,dict::text AS dictionary,
                        to_tsvector(cfg,'First 2')::text AS parsed,
                        to_tsquery(cfg,'2') @@ ANY(SELECT to_tsvector(cfg,'First 2')) AS found
                        FROM queries",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "ALTER TEXT SEARCH CONFIGURATION docs DROP MAPPING FOR asciiword;
                    UPDATE queries SET q='two:A' WHERE id=1;
                    UPDATE queries SET q=to_tsquery('simple','a <16384> ''_'' <16384> b') WHERE id=5;
                    DELETE FROM queries WHERE id=2;
                    INSERT INTO queries(id,q,d) VALUES (4,'one:*','ones');
                    CREATE OR REPLACE FUNCTION match_query(q tsquery, d tsvector)
                        RETURNS boolean LANGUAGE SQL RETURN d @@ ANY(SELECT q)",
                &[],
            )
            .unwrap();
        },
        |db| db.sql("SELECT * FROM hits ORDER BY id", &[]).unwrap().rows,
    );
    for (rows, parsed, expected) in [
        (
            initial,
            "'2':2 'first':1",
            [
                (1, Value::Bool(true)),
                (2, Value::Bool(false)),
                (3, Value::Null),
                (5, Value::Bool(true)),
            ],
        ),
        (
            changed,
            "'2':1",
            [
                (1, Value::Bool(false)),
                (3, Value::Null),
                (4, Value::Bool(true)),
                (5, Value::Bool(false)),
            ],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, hit)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["hit"], hit);
            assert_eq!(row["config_name"], Value::Str("docs".into()));
            assert_eq!(row["parsed"], Value::Str(parsed.into()));
            assert_eq!(row["found"], Value::Bool(true));
            assert_eq!(row["dictionary"], Value::Str("simple".into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_generated_search_columns_use_the_selected_configuration(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            let inserted = db.sql("CREATE TEXT SEARCH CONFIGURATION generated_words (COPY = simple);
                CREATE TABLE generated_search (
                 id int PRIMARY KEY, doc text, cfg regconfig, phrase text, base tsquery,
                 stored_query tsquery GENERATED ALWAYS AS (to_tsquery('simple', phrase)) STORED,
                 virtual_query tsquery GENERATED ALWAYS AS (to_tsquery('simple', phrase)) VIRTUAL,
                 stored_doc tsvector GENERATED ALWAYS AS (to_tsvector(cfg, doc)) STORED,
                 virtual_doc tsvector GENERATED ALWAYS AS (to_tsvector(cfg, doc)) VIRTUAL,
                 copied tsquery GENERATED ALWAYS AS (base) STORED
                );
                INSERT INTO generated_search (id, doc, cfg, phrase, base)
                VALUES (1, 'Alpha 1', 'generated_words', $$a <-> (('_' <16384> '_' <16384> '_') | ('_' <-> '_')) <-> b$$, to_tsquery('simple',$$a <16384> '_' <16384> '_' <16384> '_' <16383> b$$)),
                (2, 'Beta 2', 'simple',NULL,NULL), (3, 'Gamma 3', 'generated_words', 'word',NULL), (4, 'Delta 4', 'simple', 'four', NULL) RETURNING id, stored_query, virtual_query, stored_doc, virtual_doc, copied", &[]).unwrap();
            assert_eq!(inserted.rows.len(), 4);
            assert_eq!(
                inserted.rows[0]["virtual_query"],
                Value::Str("'a' <-32766> 'b'".into())
            );
            assert_eq!(
                inserted.rows[0]["copied"],
                Value::Str("'a' <-1> 'b'".into())
            );
        },
        |db| {
            let updated = db.sql("ALTER TEXT SEARCH CONFIGURATION generated_words DROP MAPPING FOR asciiword;
                UPDATE generated_search SET doc='New 5', phrase=$$a <16384> '_' <16384> '_' <16384> '_' <16383> b$$, base=to_tsquery('simple',$$a <-> (('_' <16384> '_' <16384> '_') | ('_' <-> '_')) <-> b$$) WHERE id=1 RETURNING id, stored_query, virtual_query, stored_doc, virtual_doc, copied", &[]).unwrap();
            assert_eq!(
                updated.rows[0]["virtual_query"],
                Value::Str("'a' <-1> 'b'".into())
            );
            assert_eq!(
                updated.rows[0]["copied"],
                Value::Str("'a' <-32766> 'b'".into())
            );
            let inserted = db.sql("DELETE FROM generated_search WHERE id=2; INSERT INTO generated_search(id,doc,cfg,phrase) VALUES(5,'Five 5','generated_words','five') RETURNING id, stored_query, virtual_query, stored_doc, virtual_doc, copied", &[]).unwrap();
            assert_eq!(inserted.rows[0]["virtual_doc"], Value::Str("'5':1".into()));
        },
        |db| {
            db.sql("SELECT id, stored_query, virtual_query, stored_doc, virtual_doc, copied FROM generated_search ORDER BY id", &[]).unwrap().rows
        },
    );
    // PostgreSQL 18.4 keeps the stored document on untouched rows after an ALTER.
    for (rows, expected) in [
        (
            initial,
            [
                (
                    1,
                    Some("'a' <-32766> 'b'"),
                    "'1':2 'alpha':1",
                    "'1':2 'alpha':1",
                    Some("'a' <-1> 'b'"),
                ),
                (2, None, "'2':2 'beta':1", "'2':2 'beta':1", None),
                (
                    3,
                    Some("'word'"),
                    "'3':2 'gamma':1",
                    "'3':2 'gamma':1",
                    None,
                ),
                (
                    4,
                    Some("'four'"),
                    "'4':2 'delta':1",
                    "'4':2 'delta':1",
                    None,
                ),
            ],
        ),
        (
            changed,
            [
                (
                    1,
                    Some("'a' <-1> 'b'"),
                    "'5':1",
                    "'5':1",
                    Some("'a' <-32766> 'b'"),
                ),
                (3, Some("'word'"), "'3':2 'gamma':1", "'3':1", None),
                (
                    4,
                    Some("'four'"),
                    "'4':2 'delta':1",
                    "'4':2 'delta':1",
                    None,
                ),
                (5, Some("'five'"), "'5':1", "'5':1", None),
            ],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, query, stored, current, copied)) in rows.iter().zip(expected) {
            let text = |input: &str| Value::Str(input.into());
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["stored_query"], query.map_or(Value::Null, text));
            assert_eq!(row["virtual_query"], row["stored_query"]);
            assert_eq!(row["stored_doc"], text(stored));
            assert_eq!(row["virtual_doc"], text(current));
            assert_eq!(row["copied"], copied.map_or(Value::Null, text));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_set_operation_page_retains_row_marks(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE marks (k integer PRIMARY KEY, n integer);
                 INSERT INTO marks VALUES (1, 2), (2, 1), (3, 30);
                 CREATE VIEW marked_page AS
                 SELECT 10 AS id UNION ALL SELECT 20 UNION ALL SELECT n FROM marks WHERE k = 3
                 ORDER BY 1 LIMIT (SELECT n FROM marks WHERE k = 1 FOR SHARE)",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE marks SET n = 1 WHERE k = 1;
                 DELETE FROM marks WHERE k = 2;
                 INSERT INTO marks VALUES (4, 2);
                 CREATE OR REPLACE VIEW marked_page AS
                 SELECT 10 AS id UNION ALL SELECT 20 UNION ALL SELECT n FROM marks WHERE k = 3
                 ORDER BY 1 LIMIT (SELECT n FROM marks WHERE k = 1 FOR NO KEY UPDATE)
                 OFFSET (SELECT n FROM marks WHERE k = 4 FOR KEY SHARE)",
                &[],
            )
            .unwrap();
        },
        |db| {
            let query = "SELECT id FROM marked_page ORDER BY id";
            let rows = db.sql(query, &[]).unwrap().rows;
            db.sql("BEGIN READ ONLY", &[]).unwrap();
            let error = db.sql(query, &[]).expect_err("lock a permanent relation");
            db.sql("ROLLBACK", &[]).unwrap();
            assert_eq!(error.sqlstate(), Some("25006"));
            (rows, error.to_string())
        },
    );
    for ((rows, error), expected, strength) in [
        (initial, &[10, 20][..], "FOR SHARE"),
        (changed, &[30][..], "FOR KEY SHARE"),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, id) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(*id));
        }
        assert_eq!(
            error,
            format!("cannot execute SELECT {strength} in a read-only transaction")
        );
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_xml_parse_options_are_independent_of_session_mode(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql("CREATE TABLE letters(id integer PRIMARY KEY, body text,
                          mark xml DEFAULT XMLPARSE(CONTENT 'ok' PRESERVE WHITESPACE));
                        INSERT INTO letters(id,body) VALUES (1,'<x/>'),(2,'<old/>'),(3,'<same/>');
                        CREATE VIEW rendered AS SELECT id, XMLPARSE(DOCUMENT body) AS item,mark FROM letters;
                        CREATE FUNCTION decorate(text) RETURNS xml LANGUAGE SQL RETURN XMLPARSE(CONTENT $1)",
                       &[]).unwrap();
        },
        |engine| {
            engine.sql("DELETE FROM letters WHERE id=2;
                        UPDATE letters SET body='<new/>' WHERE id=1;
                        INSERT INTO letters(id,body) VALUES(4,'<added/>');
                        ALTER TABLE letters RENAME COLUMN body TO entry;
                        CREATE OR REPLACE VIEW rendered AS
                           SELECT id, XMLPARSE(CONTENT entry PRESERVE WHITESPACE) AS item,mark FROM letters;
                        UPDATE letters SET entry='first<a/>second' WHERE id=4",
                       &[]).unwrap();
        },
        |engine| {
            engine.sql("SET xmloption TO DOCUMENT", &[]).unwrap();
            let rows=engine.sql("SELECT id,item::text AS item,mark::text AS mark,decorate('x<b/>')::text AS extra FROM rendered ORDER BY id",&[]).unwrap().rows;
            let definition = engine
                .sql("SELECT pg_get_viewdef('rendered'::regclass) AS body", &[])
                .unwrap()
                .rows;
            (rows, definition)
        },
    );
    for ((rows, definition), mode, expected) in [
        (
            initial,
            "XMLPARSE(DOCUMENT body STRIP WHITESPACE)",
            [(1, "<x/>"), (2, "<old/>"), (3, "<same/>")],
        ),
        (
            changed,
            "XMLPARSE(CONTENT entry PRESERVE WHITESPACE)",
            [(1, "<new/>"), (3, "<same/>"), (4, "first<a/>second")],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, xml)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["item"], Value::Str(xml.into()));
            assert_eq!(row["mark"], Value::Str("ok".into()));
            assert_eq!(row["extra"], Value::Str("x<b/>".into()));
        }
        assert!(matches!(&definition[0]["body"],Value::Str(sql) if sql.contains(mode)));
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restored_xml_exists_uses_the_stored_path_and_current_document(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(
                "CREATE TABLE library(id integer PRIMARY KEY, body xml);
                 INSERT INTO library VALUES (1, '<a/>'), (2, '<b/>'), (3, '<same/>');
                 CREATE VIEW selected AS SELECT id, XMLEXISTS('/a' PASSING body) AS matched FROM library;
                 CREATE FUNCTION picked(xml) RETURNS boolean LANGUAGE SQL RETURN XMLEXISTS('/b' PASSING $1)",
                &[],
            ).unwrap();
        },
        |engine| {
            engine.sql(
                "DELETE FROM library WHERE id=2;
                 UPDATE library SET body='<b/>' WHERE id=1;
                 INSERT INTO library VALUES (4, '<a/>');
                 ALTER TABLE library RENAME COLUMN body TO doc;
                 CREATE OR REPLACE FUNCTION picked(xml) RETURNS boolean LANGUAGE SQL RETURN XMLEXISTS('/a' PASSING $1)",
                &[],
            ).unwrap();
        },
        |engine| {
            let rows = engine
                .sql("SELECT * FROM selected ORDER BY id", &[])
                .unwrap()
                .rows;
            let functions = engine
                .sql("SELECT picked('<a/>') AS a,picked('<b/>') AS b", &[])
                .unwrap()
                .rows;
            let definition = engine
                .sql(
                    "SELECT pg_get_viewdef('selected'::regclass) AS definition",
                    &[],
                )
                .unwrap()
                .rows;
            (rows, functions, definition)
        },
    );
    for ((rows, functions, definition), ids, matches, field, a) in [
        (initial, [1, 2, 3], [true, false, false], "body", false),
        (changed, [1, 3, 4], [false, false, true], "doc", true),
    ] {
        assert_eq!(rows.len(), ids.len());
        for ((row, id), matched) in rows.iter().zip(ids).zip(matches) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["matched"], Value::Bool(matched));
        }
        assert_eq!(functions[0]["a"], Value::Bool(a));
        assert_eq!(functions[0]["b"], Value::Bool(!a));
        let Value::Str(sql) = &definition[0]["definition"] else {
            panic!("missing view definition")
        };
        assert!(
            sql.contains(&format!("XMLEXISTS(('/a'::text) PASSING ({field}))")),
            "{sql}"
        );
    }
}
