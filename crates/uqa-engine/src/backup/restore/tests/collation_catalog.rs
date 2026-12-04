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
fn custom_collations_retain_identity_and_dependencies_across_restores(#[case] provider: Provider) {
    let ((initial, initial_matches), (changed, changed_matches)) =
        compare_full_and_incremental_restores(
            provider,
            |engine| {
                engine
                .sql(
                    r#"CREATE SCHEMA forms;
                CREATE ROLE form_owner;
                CREATE COLLATION forms.letters (provider=icu, locale='und-u-ks-level1', deterministic=false);
                CREATE COLLATION forms.retired FROM pg_catalog."POSIX";
                CREATE COLLATION forms.stable (provider=builtin, locale='PG_UNICODE_FAST');
                COMMENT ON COLLATION forms.letters IS 'before';
                CREATE TABLE forms.words (id int, word text COLLATE forms.letters);
                CREATE VIEW forms.matching AS SELECT id FROM forms.words WHERE word LIKE 'stras%';
                INSERT INTO forms.words VALUES (1,'Straße'),(2,'Other'),(3,'STRASSE')"#,
                    &[],
                )
                .unwrap();
            },
            |engine| {
                engine
                    .sql(
                        r#"ALTER COLLATION forms.letters RENAME TO renamed;
                ALTER COLLATION forms.renamed OWNER TO form_owner;
                COMMENT ON COLLATION forms.renamed IS 'after';
                DROP COLLATION forms.retired;
                CREATE COLLATION forms.fresh FROM forms.stable;
                UPDATE forms.words SET word='strasse' WHERE id=2;
                DELETE FROM forms.words WHERE id=3;
                INSERT INTO forms.words VALUES (4,'Strasbourg')"#,
                        &[],
                    )
                    .unwrap();
            },
            |engine| {
                let catalog = engine
                    .sql(
                        "SELECT c.oid, c.collname, r.rolname, c.collprovider, c.colllocale,
                    c.collversion, pg_collation_actual_version(c.oid) AS actual_version,
                    obj_description(c.oid,'pg_collation') AS comment
                 FROM pg_collation c JOIN pg_roles r ON r.oid=c.collowner
                 WHERE c.collnamespace='forms'::regnamespace ORDER BY c.collname",
                        &[],
                    )
                    .unwrap()
                    .rows;
                let matches = engine
                    .sql("SELECT id FROM forms.matching ORDER BY id", &[])
                    .unwrap();
                (
                    catalog,
                    matches
                        .rows
                        .into_iter()
                        .map(|row| row["id"].clone())
                        .collect::<Vec<_>>(),
                )
            },
        );
    let names = |rows: &[uqa_sql::ResultRow]| {
        rows.iter()
            .map(|r| r["collname"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(&initial),
        ["letters", "retired", "stable"].map(|value| Value::Str(value.into()))
    );
    assert_eq!(
        names(&changed),
        ["fresh", "renamed", "stable"].map(|value| Value::Str(value.into()))
    );
    assert_eq!(initial[0]["oid"], changed[1]["oid"]);
    assert_eq!(initial[0]["comment"], Value::Str("before".into()));
    assert_eq!(changed[1]["comment"], Value::Str("after".into()));
    assert_eq!(changed[1]["rolname"], Value::Str("form_owner".into()));
    assert_eq!(initial[2], changed[2]);
    assert_eq!(changed[0]["actual_version"], Value::Str("1".into()));
    assert_eq!(initial_matches, [Value::Int(3)]);
    assert_eq!(changed_matches, [Value::Int(2), Value::Int(4)]);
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
