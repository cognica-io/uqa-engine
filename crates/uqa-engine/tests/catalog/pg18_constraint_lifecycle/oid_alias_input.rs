//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live `PostgreSQL` 18.4 evidence for the `regtype`, `regproc`, `regprocedure` and `regnamespace` input functions at analysis: a literal of one of these types, or of an array of one, in a column default, generation expression, CHECK constraint, domain default, view or prepared statement is read when the statement is analyzed, so an object the name does not find reports the input function's error there, the stored constant is the object's OID, which `pg_get_expr`, `pg_get_constraintdef` and `pg_get_viewdef` print with the output function's canonical name after a rename and which `DROP` protects as a dependency, a prepared statement keeps the OID so that `EXECUTE` shows a renamed function or type, and a statement that runs at once checks every `reg*` literal before it runs, even one its rows never evaluate.

use tempfile::TempDir;
use uqa_core::Value;
use uqa_engine::Engine;

fn verify_oid_alias_input(engine: &Engine) {
    crate::pg18_oracle::verify(
        engine,
        include_str!("../../../../../tests/parity/pg18/oid_alias_input_oracle.expected.json"),
    );
}

#[test]
fn oid_alias_input_matches_postgresql_memory() {
    verify_oid_alias_input(&Engine::new());
}

#[test]
fn oid_alias_input_matches_postgresql_sqlite() {
    let directory = TempDir::new().unwrap();
    verify_oid_alias_input(&Engine::open(&directory.path().join("oid-alias-input.db")).unwrap());
}

#[test]
fn oid_alias_errors_follow_source_and_target_analysis_order() {
    let engine = Engine::new();
    let mut mismatches = Vec::new();
    for (sql, state, message) in [
        (
            "SELECT 'absent'::regclass FROM missing_source",
            "42P01",
            "relation \"missing_source\" does not exist",
        ),
        (
            "SELECT 'absent'::regclass, missing_column",
            "42P01",
            "relation \"absent\" does not exist",
        ),
        (
            "SELECT missing_column, 'absent'::regclass",
            "42703",
            "column \"missing_column\" does not exist",
        ),
        (
            "SELECT 'absent'::regclass, 1 / 0",
            "42P01",
            "relation \"absent\" does not exist",
        ),
        (
            "SELECT 'absent'::regclass WHERE false",
            "42P01",
            "relation \"absent\" does not exist",
        ),
    ] {
        let error = engine.sql(sql, &[]).unwrap_err();
        if error.sqlstate() != Some(state) || error.to_string() != message {
            mismatches.push(format!("{sql}: {error:?}; expected {state}: {message}"));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite(1)]
#[case::sqlite_key_value(2)]
#[case::redb(3)]
fn statement_input_order_matches_postgresql(
    #[case] provider: usize,
    #[values(0, 1)] fixture: usize,
) {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("statement-input-order.db");
    let engine = match provider {
        0 => Engine::new(),
        1 => Engine::open(&path).unwrap(),
        2 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_sqlite::SQLiteKeyValueStorage::open(&path).unwrap(),
        ))
        .unwrap(),
        3 => Engine::from_persistent_provider(std::sync::Arc::new(
            uqa_storage_redb::RedbStorage::open(&path).unwrap(),
        ))
        .unwrap(),
        _ => unreachable!(),
    };
    let reference = [
        include_str!("../../../../../tests/parity/pg18/statement_input_order_oracle.expected.json"),
        include_str!(
            "../../../../../tests/parity/pg18/statement_input_clause_order_oracle.expected.json"
        ),
    ][fixture];
    crate::pg18_oracle::verify(&engine, reference);
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn type_modifiers_are_checked_before_routine_identity_lookup(#[case] provider: usize) {
    let directory = TempDir::new().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("type-modifiers"));
    db.sql(
        "CREATE SCHEMA typed_lookup;
         CREATE DOMAIN typed_lookup.d AS int;
         CREATE FUNCTION typed_lookup.foo(v typed_lookup.d) RETURNS int LANGUAGE SQL AS $$ SELECT 1 $$",
        &[],
    ).unwrap();
    for (sql, state, message) in invalid_type_modifiers() {
        let error = db.sql(sql, &[]).expect_err(sql);
        assert_eq!(error.sqlstate(), Some(state), "{sql}");
        assert_eq!(error.to_string(), message, "{sql}");
    }
    db.sql("CREATE FUNCTION typed_lookup.dest(v varchar(2)) RETURNS varchar(1) LANGUAGE SQL AS $$ SELECT v $$", &[]).unwrap();
    for (sql, expected) in [
        ("SELECT to_regtype('varchar(4)')::text", "character varying"),
        ("SELECT typed_lookup.dest('abc')::text", "abc"),
        (
            "SELECT 'typed_lookup.dest(varchar(3))'::regprocedure::text",
            "typed_lookup.dest(character varying)",
        ),
    ] {
        assert_eq!(text_at(&db, sql, 0), expected, "{sql}");
    }
}

fn invalid_type_modifiers() -> [(&'static str, &'static str, &'static str); 21] {
    [
        ("SELECT 'typed_lookup.d(7)'::regtype::text", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("SELECT to_regtype('typed_lookup.d(7)')::text", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("SELECT 1::typed_lookup.d(7)", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("CREATE TABLE sample (v typed_lookup.d(7))", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("CREATE FUNCTION typed_lookup.foo(v typed_lookup.d(7)) RETURNS int LANGUAGE SQL AS $$ SELECT 1 $$", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("SELECT 'typed_lookup.foo(typed_lookup.d(7))'::regprocedure::text", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("SELECT pg_typeof(NULL::typed_lookup.d(7)[])::text", "42601", "type modifier is not allowed for type \"typed_lookup.d[]\""),
        ("SELECT 'pg_catalog.int4(2)'::regtype::text", "42601", "type modifier is not allowed for type \"pg_catalog.int4\""),
        ("SELECT 'pg_catalog.varchar(0)'::regtype::text", "22023", "length for type varchar must be at least 1"),
        ("SELECT 'pg_catalog.numeric(0)'::regtype::text", "22023", "NUMERIC precision 0 must be between 1 and 1000"),
        ("SELECT to_regtype('numeric(0)')", "22023", "NUMERIC precision 0 must be between 1 and 1000"),
        ("SELECT 'length(varchar(0))'::regprocedure::text", "22023", "length for type varchar must be at least 1"),
        ("CREATE FUNCTION typed_lookup.dest(v numeric(0)) RETURNS int LANGUAGE SQL AS $$ SELECT 1 $$", "22023", "NUMERIC precision 0 must be between 1 and 1000"),
        ("SELECT 'typed_lookup.d(3)[]'::regtype::text", "42601", "type modifier is not allowed for type \"typed_lookup.d[]\""),
        ("SELECT 'pg_catalog.int4(7)[]'::regtype::text", "42601", "type modifier is not allowed for type \"pg_catalog.int4[]\""),
        ("SELECT 'typed_lookup.foo(typed_lookup.d(7)[])'::regprocedure::text", "42601", "type modifier is not allowed for type \"typed_lookup.d[]\""),
        ("CREATE FUNCTION typed_lookup.bad_result() RETURNS typed_lookup.d(3) LANGUAGE SQL AS $$ SELECT 1 $$", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("CREATE FUNCTION typed_lookup.bad_numeric() RETURNS numeric(0) LANGUAGE SQL AS $$ SELECT 1 $$", "22023", "NUMERIC precision 0 must be between 1 and 1000"),
        ("SELECT to_regprocedure('typed_lookup.foo(typed_lookup.d(7))')::text", "42601", "type modifier is not allowed for type \"typed_lookup.d\""),
        ("SELECT to_regtype('pg_catalog.int4(1)')::text", "42601", "type modifier is not allowed for type \"pg_catalog.int4\""),
        ("SELECT to_regtype('typed_lookup.d(2)[]')::text", "42601", "type modifier is not allowed for type \"typed_lookup.d[]\""),
    ]
}

fn text_at(engine: &Engine, sql: &str, column: usize) -> String {
    match engine.sql(sql, &[]).unwrap().value_at(0, column) {
        Some(Value::Str(text)) => text.clone(),
        other => panic!("{sql}: {other:?}"),
    }
}

/// Defaults and views store `regtype`, `regproc` and `regnamespace` constants as OIDs, so a reopened database prints and resolves them by the objects' current names.
#[test]
fn oid_alias_constants_survive_reopening() {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("oid-alias-reopen.db");
    {
        let engine = Engine::open(&path).unwrap();
        engine
            .sql("CREATE TYPE oa_enum AS ENUM ('a')", &[])
            .unwrap();
        engine
            .sql(
                "CREATE FUNCTION oa_fn(int) RETURNS int LANGUAGE sql AS 'SELECT $1'",
                &[],
            )
            .unwrap();
        engine
            .sql(
                "CREATE TABLE oa_t (a regtype DEFAULT 'oa_enum', b regproc DEFAULT 'oa_fn', c regprocedure DEFAULT 'oa_fn(int)', d regnamespace DEFAULT 'public', e regtype[] DEFAULT '{oa_enum,int4}')",
                &[],
            )
            .unwrap();
        engine
            .sql(
                "CREATE VIEW oa_v AS SELECT 'oa_enum'::regtype AS t, 'oa_fn(int)'::regprocedure AS p",
                &[],
            )
            .unwrap();
        engine
            .sql("ALTER TYPE oa_enum RENAME TO oa_enum2", &[])
            .unwrap();
        engine
            .sql("ALTER FUNCTION oa_fn(int) RENAME TO oa_fn2", &[])
            .unwrap();
    }
    let engine = Engine::open(&path).unwrap();
    engine.sql("INSERT INTO oa_t DEFAULT VALUES", &[]).unwrap();
    let row = "SELECT a::text, b::text, c::text, d::text, e::text FROM oa_t";
    assert_eq!(text_at(&engine, row, 0), "oa_enum2");
    assert_eq!(text_at(&engine, row, 1), "oa_fn2");
    assert_eq!(text_at(&engine, row, 2), "oa_fn2(integer)");
    assert_eq!(text_at(&engine, row, 3), "public");
    assert_eq!(text_at(&engine, row, 4), "{oa_enum2,integer}");
    let defaults = "SELECT string_agg(pg_get_expr(adbin, adrelid), ', ' ORDER BY adnum) FROM pg_attrdef WHERE adrelid = 'oa_t'::regclass";
    assert_eq!(
        text_at(&engine, defaults, 0),
        "'oa_enum2'::regtype, 'oa_fn2'::regproc, 'oa_fn2(integer)'::regprocedure, 'public'::regnamespace, '{oa_enum2,integer}'::regtype[]"
    );
    let view = "SELECT t::text, p::text FROM oa_v";
    assert_eq!(text_at(&engine, view, 0), "oa_enum2");
    assert_eq!(text_at(&engine, view, 1), "oa_fn2(integer)");
    assert_eq!(
        text_at(&engine, "SELECT pg_get_viewdef('oa_v'::regclass, true)", 0),
        " SELECT 'oa_enum2'::regtype AS t,\n    'oa_fn2(integer)'::regprocedure AS p;"
    );
}
