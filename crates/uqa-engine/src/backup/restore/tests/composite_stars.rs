//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;
use uqa_sql::{result::format_postgres_text, ColumnType};

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn composite_stars_preserve_attribute_names_and_positions(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TYPE address_value AS (city text, retired int, code int);
                 ALTER TYPE address_value DROP ATTRIBUTE retired;
                 CREATE TABLE people(id integer PRIMARY KEY, location address_value);
                 INSERT INTO people VALUES (1, ROW('Paris',1)),(2, NULL),(3,ROW('Busan',3));
                 CREATE VIEW repeated(a,b) AS SELECT (s).* FROM (SELECT 1 AS x,2 AS x) s;
                 CREATE FUNCTION repeated_fields() RETURNS TABLE(a int,b int)
                   LANGUAGE sql BEGIN ATOMIC SELECT (s).* FROM (SELECT 3 AS x,4 AS x) s; END;
                 CREATE VIEW addresses AS SELECT id,(location).* FROM people;
                 CREATE FUNCTION address_fields(a address_value) RETURNS TABLE(city text,code int)
                   LANGUAGE sql BEGIN ATOMIC SELECT (a).*; END;
                 CREATE FUNCTION address_values(a address_value) RETURNS TABLE(city text,code int)
                   LANGUAGE sql BEGIN ATOMIC VALUES ((a).*); END;
                 CREATE FUNCTION previous_city(a address_value) RETURNS text LANGUAGE sql RETURN a.city;
                 CREATE FUNCTION city_of(a address_value) RETURNS text
                   LANGUAGE sql RETURN city_of.a.city;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "UPDATE people SET location=ROW('Lisbon',5)::address_value WHERE id=1;
                 DELETE FROM people WHERE id=2;
                 INSERT INTO people VALUES(4,ROW('Seoul',6));
                 DROP FUNCTION previous_city(address_value);",
                &[],
            )
            .unwrap();
            let order = db.sql("SELECT id FROM people", &[]).unwrap().rows;
            db.sql(
                "ALTER TYPE address_value RENAME ATTRIBUTE city TO locality;
                 CREATE FUNCTION town_of(a address_value) RETURNS text LANGUAGE sql RETURN a.locality;",
                &[],
            )
            .unwrap();
            assert_eq!(db.sql("SELECT id FROM people", &[]).unwrap().rows, order);
        },
        |db| {
            for (sql, expected) in [
                ("SELECT * FROM repeated", [1, 2]),
                ("SELECT * FROM repeated_fields()", [3, 4]),
            ] {
                let fields = db.sql(sql, &[]).unwrap();
                assert_eq!(fields.rows.len(), 1);
                assert_eq!(fields.rows[0]["a"], Value::Int(expected[0]));
                assert_eq!(fields.rows[0]["b"], Value::Int(expected[1]));
            }
            let rows = db
                .sql("SELECT id,city,code FROM addresses ORDER BY id", &[])
                .unwrap();
            let output = db
                .sql(
                    "SELECT * FROM address_fields(ROW('Rome',7)::address_value)",
                    &[],
                )
                .unwrap();
            let values = db
                .sql(
                    "SELECT * FROM address_values(ROW('Rome',7)::address_value)",
                    &[],
                )
                .unwrap();
            assert_eq!(output.rows, values.rows);
            let definitions = db.sql(
                "SELECT pg_get_viewdef('addresses'::regclass) AS v, pg_get_functiondef('address_fields(address_value)'::regprocedure) AS f", &[]
            ).unwrap();
            let cities = db
                .sql(
                    "SELECT city_of(location) AS place FROM people ORDER BY id",
                    &[],
                )
                .unwrap();
            let definition = db.sql(
                "SELECT proname, pg_get_functiondef(oid) AS definition
                 FROM pg_proc WHERE proname IN ('city_of','previous_city','town_of') ORDER BY proname",
                &[],
            ).unwrap();
            (
                rows.rows,
                output.rows,
                definitions.rows,
                cities.rows,
                definition.rows,
                db.get_query_document_metadata("people", 3)
                    .unwrap()
                    .unwrap(),
                db.sql("SELECT id FROM people", &[]).unwrap().rows,
            )
        },
    );
    // Re-encoding the renamed field preserves every surviving tuple's position, including the untouched row between the deleted row and the new versions.
    assert!(before.5.tuple_location().is_some());
    assert_eq!(before.5, after.5);
    assert_eq!(before.0.len(), 3);
    assert_eq!(after.0.len(), 3);
    assert_eq!(text(&before.0[0]["city"]), "Paris");
    assert_eq!(before.0[1]["code"], Value::Null);
    assert_eq!(text(&after.0[0]["city"]), "Lisbon");
    assert_eq!(before.0[2], after.0[1]);
    assert_eq!(text(&after.0[2]["city"]), "Seoul");
    assert_eq!(before.1, after.1);
    assert_eq!(text(&after.1[0]["city"]), "Rome");
    for state in [&before, &after] {
        assert_eq!(state.3.len(), state.0.len());
        for (city, row) in state.3.iter().zip(&state.0) {
            assert_eq!(city["place"], row["city"]);
        }
    }
    assert_eq!(before.4.len(), 2);
    assert_eq!(after.4.len(), 2);
    assert_eq!(text(&before.4[1]["proname"]), "previous_city");
    assert_eq!(text(&after.4[1]["proname"]), "town_of");
    assert!(text(&after.4[1]["definition"]).contains(".locality"));
    assert!(text(&before.4[0]["definition"]).contains(".city"));
    assert!(text(&after.4[0]["definition"]).contains(".locality"));
    for column in ["v", "f"] {
        assert!(text(&before.2[0][column]).contains(".city AS city"));
        assert!(text(&after.2[0][column]).contains(".locality AS city"));
    }
}

fn text(v: &Value) -> String {
    format_postgres_text(v, &ColumnType::Text, None).unwrap()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn stored_row_fields_keep_selected_positions_across_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TYPE pair AS (a int, b int);
                 CREATE FUNCTION field_pair() RETURNS pair LANGUAGE sql BEGIN ATOMIC
                     SELECT ROW((s).*)::pair FROM (SELECT 1 AS x,2 AS x) s; END;
                 CREATE VIEW nested_fields(a,b) AS
                     SELECT (q.r).* FROM (SELECT s AS r FROM (SELECT 3 AS x,'four'::text AS x) s) q;
                 CREATE VIEW old_fields AS SELECT ROW(t.*)::pair AS p FROM (SELECT 7 AS x,8 AS x) t;",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "CREATE OR REPLACE FUNCTION field_pair() RETURNS pair LANGUAGE sql BEGIN ATOMIC
                     SELECT ROW((q.r).*)::pair FROM (SELECT s AS r FROM (SELECT 5 AS x,6 AS x) s) q; END;
                 DROP VIEW old_fields;
                 CREATE VIEW new_fields AS SELECT ROW(t.*)::pair AS p FROM (SELECT 9 AS x,10 AS x) t;",
                &[],
            ).unwrap();
        },
        |db| {
            let row = db.sql("SELECT (field_pair()).*", &[]).unwrap();
            let nested = db.sql("SELECT * FROM nested_fields", &[]).unwrap();
            let views = db
                .sql(
                    "SELECT relname FROM pg_class WHERE relname IN ('old_fields','new_fields')",
                    &[],
                )
                .unwrap();
            assert_eq!(views.rows.len(), 1);
            let view = text(&views.rows[0]["relname"]);
            let fields = db.sql(&format!("SELECT (p).* FROM {view}"), &[]).unwrap();
            let integers = |result: &uqa_sql::SQLResult| {
                assert_eq!(
                    result.column_types,
                    [Some(ColumnType::Integer), Some(ColumnType::Integer)]
                );
                assert_eq!(result.rows.len(), 1);
                ["a", "b"].map(|label| {
                    format_postgres_text(&result.rows[0][label], &ColumnType::Integer, None)
                        .unwrap()
                })
            };
            (integers(&row), nested.rows, view, integers(&fields))
        },
    );
    assert_eq!(before.1, after.1);
    assert_eq!(before.1[0]["a"], Value::Int(3));
    assert_eq!(text(&before.1[0]["b"]), "four");
    assert_eq!(before.0, ["1", "2"]);
    assert_eq!(before.2, "old_fields");
    assert_eq!(before.3, ["7", "8"]);
    assert_eq!(after.0, ["5", "6"]);
    assert_eq!(after.2, "new_fields");
    assert_eq!(after.3, ["9", "10"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn grouping_set_targets_keep_equal_fields_separate_after_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE grouping_input(x integer);
                 INSERT INTO grouping_input VALUES (2),(2),(2);
                 CREATE VIEW subtotals(a,b,n) AS SELECT (ROW(x,x)).*,count(*) FROM grouping_input
                   GROUP BY DISTINCT GROUPING SETS ((1),(2),(1),());
                 CREATE FUNCTION pair_counts() RETURNS TABLE (a int,b int,n bigint)
                   LANGUAGE SQL BEGIN ATOMIC SELECT 2,2,count(*) FROM grouping_input GROUP BY ROLLUP(1,2); END;",
                 &[]).unwrap();
        },
        |db| {
            db.sql(
                "INSERT INTO grouping_input VALUES (2);
                 CREATE OR REPLACE FUNCTION pair_counts() RETURNS TABLE (a int,b int,n bigint)
                   LANGUAGE SQL BEGIN ATOMIC SELECT 2,2,count(*) FROM grouping_input GROUP BY GROUPING SETS ((2),()); END;",
                 &[]).unwrap();
        },
        |db| {
            let view = db
                .sql("SELECT * FROM subtotals ORDER BY a,b,n", &[])
                .unwrap();
            let routine = db
                .sql("SELECT * FROM pair_counts() ORDER BY a,b,n", &[])
                .unwrap();
            (view.rows, routine.rows)
        },
    );
    for (state, n) in [(&before, 3), (&after, 4)] {
        assert_eq!(state.0.len(), 3);
        for (index, row) in state.0.iter().enumerate() {
            assert_eq!(
                row["a"],
                if index == 0 {
                    Value::Int(2)
                } else {
                    Value::Null
                }
            );
            assert_eq!(
                row["b"],
                if index == 1 {
                    Value::Int(2)
                } else {
                    Value::Null
                }
            );
            assert_eq!(row["n"], Value::Int(n));
        }
    }
    assert_eq!(before.1.len(), 3);
    assert_eq!(before.1[2]["a"], Value::Null);
    assert_eq!(after.1.len(), 2);
    assert_eq!(after.1[1]["a"], Value::Int(2));
    assert_eq!(after.1[1]["b"], Value::Null);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn stored_range_definitions_reparse_after_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TABLE left_item(a int);
                 CREATE TABLE right_item(b int);
                 INSERT INTO left_item VALUES (7);
                 INSERT INTO right_item VALUES (8);
                 CREATE VIEW picked AS SELECT x_1 FROM (SELECT 1 AS x,2 AS x,3 AS x_1);
                 CREATE VIEW keyed AS SELECT x_1 FROM
                    (SELECT 10 AS x,20 AS x,7 AS x_1) l JOIN left_item r(x_1) USING (x_1);
                 CREATE VIEW nested_join AS SELECT j.a FROM
                    (left_item AS j JOIN right_item AS r ON j.a < r.b) AS j;
                 CREATE FUNCTION joined_pair() RETURNS record LANGUAGE SQL BEGIN ATOMIC
                    SELECT j FROM (left_item CROSS JOIN right_item) j;
                 END;",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "DELETE FROM right_item;
                 INSERT INTO right_item VALUES (9);
                 ALTER TABLE right_item RENAME COLUMN b TO next_b;
                 CREATE OR REPLACE VIEW picked AS WITH pairs AS
                   (SELECT 4 AS x,5 AS x,6 AS x_1) SELECT x_1 FROM pairs;",
                &[],
            )
            .unwrap();
        },
        |db| {
            let definitions = db
                .sql(
                    "SELECT pg_get_viewdef('picked'::regclass) AS v,
                        pg_get_functiondef('joined_pair()'::regprocedure) AS f",
                    &[],
                )
                .unwrap();
            let row = &definitions.rows[0];
            let Value::Str(view) = &row["v"] else {
                panic!("missing view definition")
            };
            let Value::Str(function) = &row["f"] else {
                panic!("missing function definition")
            };
            for name in ["keyed", "nested_join"] {
                let stored = db.sql(&format!("SELECT * FROM {name}"), &[]).unwrap();
                assert_eq!(stored.rows.len(), 1);
                let sql = format!("SELECT pg_get_viewdef('{name}'::regclass) AS definition");
                let result = db.sql(&sql, &[]).unwrap();
                let definition = text(&result.rows[0]["definition"]);
                assert_eq!(
                    db.sql(&definition, &[]).unwrap().rows,
                    stored.rows,
                    "{definition}"
                );
            }
            let selected = db.sql(view, &[]).unwrap();
            assert_eq!(
                selected.rows,
                db.sql("SELECT * FROM picked", &[]).unwrap().rows
            );
            assert!(function.contains("j.*::record AS j"));
            let joined = db.sql("SELECT joined_pair()::text AS pair", &[]).unwrap();
            (definitions.rows, selected.rows, joined.rows)
        },
    );
    assert_eq!(before.1[0]["x_1"], Value::Int(3));
    assert_eq!(after.1[0]["x_1"], Value::Int(6));
    assert_eq!(before.2[0]["pair"], Value::Str("(7,8)".into()));
    assert_eq!(after.2[0]["pair"], Value::Str("(7,9)".into()));
    assert_eq!(before.0[0]["f"], after.0[0]["f"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn composite_rewrite_replaces_value_keys(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TYPE station AS (city text,zone int);
                CREATE TABLE stations (location station);
                CREATE INDEX by_place ON stations (location);
                INSERT INTO stations VALUES (ROW('Paris',1)), (NULL);",
                &[],
            )
            .unwrap();
            db.add_document(
                "stations",
                3,
                [(
                    "location".into(),
                    Value::Record(uqa_core::RecordValue::new(vec![
                        ("city".into(), Value::Str("Busan".into())),
                        ("zone".into(), Value::Int(2)),
                    ])),
                )]
                .into_iter()
                .collect(),
            )
            .unwrap();
        },
        |db| {
            db.sql("ALTER TYPE station ADD ATTRIBUTE line text", &[])
                .unwrap();
        },
        |db| {
            let row = db.get_raw_live_document("stations", 3).unwrap().unwrap();
            let key = &row["location"];
            let field = uqa_storage::ValueIndexKey::from("location");
            let mut ids = Vec::new();
            assert!(db
                .visit_value_index_equal("stations", &field, key, &mut |id| {
                    ids.push(id);
                    Ok(())
                })
                .unwrap());
            assert_eq!(ids, [3], "{key:?}");
            key.clone()
        },
    );
    assert_ne!(before, after);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn composite_rewrite_preserves_virtual_text_postings(#[case] provider: Provider) {
    fn hits(db: &crate::Engine) -> Vec<uqa_core::DocId> {
        let table = db.require_table("notes").unwrap();
        let postings = table
            .inverted_index
            .read()
            .get_posting_list("label", "orchid")
            .unwrap();
        postings.doc_ids().collect()
    }
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TYPE detail AS (color text, size int);
                 CREATE TABLE notes (body text, data detail, label text GENERATED ALWAYS AS (lower(body)) VIRTUAL);
                 INSERT INTO notes VALUES ('Orchid', ROW('red',1));",
                &[],
            ).unwrap();
            db.add_fts_field("notes", "label".into()).unwrap();
            assert_eq!(hits(db), [1]);
            db.sql(
                "INSERT INTO notes VALUES ('Orchid', ROW('pink',2)), ('Orchid', NULL)",
                &[],
            )
            .unwrap();
            assert_eq!(hits(db), [1, 2, 3]);
        },
        |db| {
            db.sql("ALTER TYPE detail RENAME ATTRIBUTE size TO height", &[])
                .unwrap();
            assert_eq!(hits(db), [1, 2, 3]);
            db.sql(
                "UPDATE notes SET body='Lily' WHERE (data).height=2;
                DELETE FROM notes WHERE data IS NULL;
                INSERT INTO notes VALUES ('ORCHID', ROW('blue',3))",
                &[],
            )
            .unwrap();
            assert_eq!(hits(db), [1, 4]);
        },
        |db| {
            let raw = db.get_raw_live_document("notes", 1).unwrap().unwrap();
            assert!(!raw.contains_key("label"));
            let colors = db.sql("SELECT (data).color AS color FROM notes WHERE text_match(label, 'orchid') AND data IS NOT NULL ORDER BY color", &[]).unwrap();
            (
                hits(db),
                colors
                    .rows
                    .iter()
                    .map(|row| text(&row["color"]))
                    .collect::<Vec<_>>(),
            )
        },
    );
    assert_eq!(before.0, [1, 2, 3]);
    assert_eq!(after.0, [1, 4]);
    assert_eq!(before.1, ["pink", "red"]);
    assert_eq!(after.1, ["blue", "red"]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn schema_rewrites_preserve_direct_vectors(#[case] provider: Provider) {
    fn hits(db: &crate::Engine) -> [Vec<uqa_core::DocId>; 2] {
        let table = db.require_table("stops").unwrap();
        let fields = table.vector_indexes.read();
        let index = fields.get("direction").unwrap();
        [[1.0, 0.0], [0.0, 1.0]].map(|query| {
            index
                .search_threshold(&query, 0.9)
                .unwrap()
                .iter()
                .map(|p| p.doc_id)
                .collect()
        })
    }
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE TYPE station AS (city text, zone int);
                CREATE TABLE stops(location station, detail int);
                INSERT INTO stops VALUES (ROW('Paris',1), 7), (NULL, 8), (ROW('Seoul',2), 9)",
                &[],
            )
            .unwrap();
            db.create_vector_field("stops", "direction", 2).unwrap();
            db.add_vector_values(
                "stops",
                1,
                "direction",
                vec![vec![1.0, 0.0], vec![0.0, 1.0]],
            )
            .unwrap();
            db.add_vector("stops", 2, "direction", vec![1.0, 0.0])
                .unwrap();
            db.add_vector("stops", 3, "direction", vec![0.0, 1.0])
                .unwrap();
            assert_eq!(hits(db), [vec![1, 2], vec![1, 3]]);
        },
        |db| {
            for change in [
                "ALTER TYPE station ADD ATTRIBUTE line text",
                "ALTER TYPE station RENAME ATTRIBUTE city TO name",
                "ALTER TYPE station DROP ATTRIBUTE zone",
                "ALTER TABLE stops RENAME COLUMN detail TO distance",
                "ALTER TABLE stops DROP COLUMN distance",
            ] {
                db.sql(change, &[]).unwrap();
                assert_eq!(hits(db), [vec![1, 2], vec![1, 3]], "{change}");
            }
            assert!(db
                .update_document_fields(
                    "stops",
                    2,
                    [("location".into(), Value::Null)].into_iter().collect(),
                    std::collections::BTreeMap::new(),
                )
                .unwrap());
            assert_eq!(hits(db), [vec![1], vec![1, 3]]);
            db.add_vector_values("stops", 2, "direction", vec![vec![0.0, 1.0]])
                .unwrap();
            db.sql(
                "DELETE FROM stops WHERE (location).name='Seoul';
                INSERT INTO stops VALUES(ROW('Busan','Blue'))",
                &[],
            )
            .unwrap();
            db.add_vector("stops", 4, "direction", vec![1.0, 0.0])
                .unwrap();
        },
        hits,
    );
    assert_eq!(before, [vec![1, 2], vec![1, 3]]);
    assert_eq!(after, [vec![1, 4], vec![1, 2]]);
}
