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
fn restored_views_keep_the_selected_argument_observers(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE SCHEMA observers;
                CREATE FUNCTION observers.pg_typeof(integer) RETURNS text LANGUAGE SQL IMMUTABLE AS $$ SELECT 'user'::text $$;
                CREATE FUNCTION observers."coalesce"(integer,integer) RETURNS integer LANGUAGE SQL IMMUTABLE AS $$ SELECT $1 + $2 $$;
                CREATE TABLE observations(id int PRIMARY KEY, value text COLLATE "C");
                INSERT INTO observations VALUES (1,'a'),(2,'b'),(4,'same');
                CREATE VIEW observed AS SELECT id, value,
                    observers.pg_typeof(id) AS custom, pg_catalog.pg_typeof(id)::text AS kind,
                    pg_catalog.pg_collation_for(value) AS locale, COALESCE(value,'absent') AS picked,
                    observers."coalesce"(id,2) AS added, GREATEST(id,2) AS greatest,
                    LEAST(id,2) AS least, NULLIF(id,2) AS unequal FROM observations"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql(
                    r#"ALTER FUNCTION observers.pg_typeof(integer) RENAME TO selected_type;
                ALTER FUNCTION observers."coalesce"(integer,integer) RENAME TO added_pair;
                UPDATE observations SET value='changed' WHERE id=2;
                DELETE FROM observations WHERE id=1;
                INSERT INTO observations VALUES (3,NULL)"#,
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql("SELECT * FROM observed ORDER BY id", &[])
                .unwrap()
                .rows
        },
    );
    for (rows, values) in [
        (
            &initial,
            [(1, Some("a")), (2, Some("b")), (4, Some("same"))],
        ),
        (
            &changed,
            [(2, Some("changed")), (3, None), (4, Some("same"))],
        ),
    ] {
        assert_eq!(rows.len(), values.len());
        for (row, (id, value)) in rows.iter().zip(values) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(
                row["value"],
                value.map_or(Value::Null, |s| Value::Str(s.into()))
            );
            assert_eq!(row["picked"], Value::Str(value.unwrap_or("absent").into()));
            assert_eq!(row["added"], Value::Int(id + 2));
            assert_eq!(row["greatest"], Value::Int(id.max(2)));
            assert_eq!(row["least"], Value::Int(id.min(2)));
            assert_eq!(
                row["unequal"],
                if id == 2 { Value::Null } else { Value::Int(id) }
            );
            assert_eq!(row["kind"], Value::Str("integer".into()));
            assert_eq!(row["custom"], Value::Str("user".into()));
            assert_eq!(row["locale"], Value::Str(r#""C""#.into()));
        }
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn installed_icu_call_collations_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(r#"CREATE TABLE source_text (id int, name text COLLATE "tr-x-icu");
                CREATE VIEW lowered_text AS SELECT id, lower(name) AS folded, name < 'Z' AS before_z FROM source_text;
                INSERT INTO source_text VALUES (1,'I'),(3,'Z'),(4,'Ö')"#, &[]).unwrap();
        },
        |engine| {
            engine
                .sql("UPDATE source_text SET name='A' WHERE id=3; DELETE FROM source_text WHERE id=4; INSERT INTO source_text VALUES (2,'İstanbul')", &[])
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "SELECT id, folded, before_z, COLLATION FOR (folded) AS locale FROM lowered_text ORDER BY folded",
                    &[],
                )
                .unwrap()
                .rows
        },
    );
    for (rows, expected) in [
        (&initial, [(1, "ı", true), (4, "ö", true), (3, "z", false)]),
        (
            &changed,
            [(3, "a", true), (1, "ı", true), (2, "istanbul", true)],
        ),
    ] {
        assert_eq!(rows.len(), expected.len());
        for (row, (id, text, before_z)) in rows.iter().zip(expected) {
            assert_eq!(row["id"], Value::Int(id));
            assert_eq!(row["folded"], Value::Str(text.into()));
            assert_eq!(row["before_z"], Value::Bool(before_z));
            assert_eq!(row["locale"], Value::Str("\"tr-x-icu\"".into()));
        }
    }
}
