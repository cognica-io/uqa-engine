//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::Value;

fn database() -> uqa_engine::Engine {
    let db = DatabaseStartup::default()
        .with_extensions(registry().unwrap())
        .in_memory()
        .unwrap();
    db.sql("CREATE EXTENSION rational", &[]).unwrap();
    db
}

fn fail(db: &uqa_engine::Engine, query: &str, expected: &str) {
    match db.sql(query, &[]) {
        Err(error) => assert_eq!(error.sqlstate(), Some(expected), "{query} {error:?}"),
        Ok(_) => panic!("unexpected success for {query}"),
    }
}

fn run(db: &uqa_engine::Engine, query: &str) {
    db.sql(query, &[])
        .unwrap_or_else(|error| panic!("{query} {error:?}"));
}

fn check(db: &uqa_engine::Engine, query: &str, expected: &Value) {
    let result = db
        .sql(query, &[])
        .unwrap_or_else(|error| panic!("{query} {error:?}"));
    assert_eq!(result.rows.len(), 1, "{query}");
    assert_eq!(&result.rows[0]["v"], expected, "{query}");
}

#[test]
fn declared_procedure_survives_a_rename_and_controls_removal() {
    let db = database();
    let query = "SELECT '9/6'::rational::integer AS v";
    fail(&db, query, "42846");
    run(&db, "CREATE SCHEMA conversions");
    run(&db,"CREATE FUNCTION conversions.part(rational) RETURNS integer LANGUAGE SQL IMMUTABLE STRICT AS $$ SELECT split_part($1::text, '/', 1)::integer $$");
    run(
        &db,
        "CREATE FUNCTION conversions.part(integer) RETURNS integer LANGUAGE SQL AS $$ SELECT 7 $$",
    );
    run(
        &db,
        "CREATE CAST (rational AS integer) WITH FUNCTION conversions.part(rational)",
    );
    check(&db, query, &Value::Int(3));
    check(&db,"SELECT castfunc='conversions.part(rational)'::regprocedure AND castcontext='e' AND castmethod='f' AS v FROM pg_catalog.pg_cast WHERE castsource='rational'::regtype AND casttarget='integer'::regtype",&Value::Bool(true));
    check(&db,"SELECT pg_describe_object('pg_cast'::regclass,oid,0) AS v FROM pg_cast WHERE castsource='rational'::regtype",&Value::Str("cast from rational to integer".into()));
    run(
        &db,
        "ALTER FUNCTION conversions.part(rational) RENAME TO numeral",
    );
    run(
        &db,
        "CREATE FUNCTION conversions.part(rational) RETURNS integer LANGUAGE SQL AS $$ SELECT 2 $$",
    );
    check(&db, query, &Value::Int(3));
    fail(&db, "DROP FUNCTION conversions.numeral(rational)", "2BP01");
    run(&db, "DROP FUNCTION conversions.numeral(rational) CASCADE");
    fail(&db, query, "42846");
    run(&db, "DROP CAST IF EXISTS (rational AS integer)");
    db.close().unwrap();
}

#[test]
fn assignment_and_explicit_syntax_pass_distinct_third_arguments() {
    let db = database();
    run(&db,"CREATE FUNCTION assigned(rational,integer,boolean) RETURNS integer LANGUAGE SQL AS $$ SELECT CASE WHEN $3 THEN 2 ELSE 1 END $$");
    run(&db, "CREATE TABLE destinations(v integer)");
    let insert = "INSERT INTO destinations VALUES ('9/6'::rational)";
    run(
        &db,
        "CREATE CAST (rational AS integer) WITH FUNCTION assigned(rational,integer,boolean)",
    );
    fail(&db, insert, "42804");
    run(&db, "DROP CAST (rational AS integer)");
    run(&db,"CREATE CAST (rational AS integer) WITH FUNCTION assigned(rational,integer,boolean) AS ASSIGNMENT");
    run(&db, insert);
    check(&db, "SELECT v FROM destinations", &Value::Int(1));
    check(&db, "SELECT '1/2'::rational::integer AS v", &Value::Int(2));
    fail(&db, "SELECT 1+'1/2'::rational", "42883");
    db.close().unwrap();
}

#[test]
fn implicit_cast_participates_in_overload_resolution() {
    let db = database();
    run(
        &db,
        "CREATE FUNCTION unit(rational) RETURNS integer LANGUAGE SQL AS $$ SELECT 1 $$",
    );
    run(&db,"CREATE FUNCTION offset_by(value integer) RETURNS integer LANGUAGE SQL AS $$ SELECT $1 + 9 $$");
    run(
        &db,
        "CREATE CAST (rational AS integer) WITH FUNCTION unit(rational) AS IMPLICIT",
    );
    check(&db, "SELECT 9+'1/2'::rational AS v", &Value::Int(10));
    check(
        &db,
        "SELECT offset_by('1/2'::rational) AS v",
        &Value::Int(10),
    );
    run(
        &db,
        "CREATE FUNCTION offset_by(value rational) RETURNS integer LANGUAGE SQL AS $$ SELECT 42 $$",
    );
    check(
        &db,
        "SELECT offset_by('1/2'::rational) AS v",
        &Value::Int(42),
    );
    db.close().unwrap();
}

#[test]
fn inout_uses_the_bound_source_output_and_destination_input() {
    let db = database();
    run(&db, "CREATE CAST (integer AS rational) WITH INOUT");
    check(
        &db,
        "SELECT 5::rational::text AS v",
        &Value::Str("5/1".into()),
    );
    run(&db, "CREATE CAST (rational AS integer) WITH INOUT");
    fail(&db, "SELECT '1/2'::rational::integer", "22P02");
    run(&db, "BEGIN");
    run(&db, "DROP CAST (rational AS integer)");
    run(&db, "ROLLBACK");
    fail(&db, "SELECT '2/3'::rational::integer", "22P02");
    run(
        &db,
        "ALTER EXTENSION rational ADD CAST (rational AS integer)",
    );
    fail(&db, "DROP CAST (rational AS integer)", "2BP01");
    run(
        &db,
        "ALTER EXTENSION rational DROP CAST (rational AS integer)",
    );
    run(&db, "DROP CAST (rational AS integer)");
    db.close().unwrap();
}

#[test]
fn invalid_casts_fail_before_publishing_a_catalog_tuple() {
    let db = database();
    for (name, signature, result) in [
        ("zero_arg", "", "integer"),
        ("unrelated", "integer", "integer"),
        ("bad_result", "rational", "text"),
        ("bad_typmod", "rational,text", "integer"),
        ("bad_context", "rational,integer,integer", "integer"),
        ("many_rows", "rational", "SETOF integer"),
    ] {
        let output_type = result.strip_prefix("SETOF ").unwrap_or(result);
        run(&db,&format!("CREATE FUNCTION {name}({signature}) RETURNS {result} LANGUAGE SQL AS $$ SELECT NULL::{output_type} $$"));
        fail(
            &db,
            &format!("CREATE CAST (rational AS integer) WITH FUNCTION {name}({signature})"),
            "42P17",
        );
    }
    for (stmt, state) in [
        (
            "CREATE CAST (integer AS rational) WITHOUT FUNCTION",
            "42P17",
        ),
        (
            "CREATE CAST (rational AS rational) WITHOUT FUNCTION",
            "42P17",
        ),
        ("CREATE CAST (integer AS anyarray) WITH INOUT", "42809"),
        ("CREATE CAST (anyelement AS rational) WITH INOUT", "42809"),
        ("CREATE CAST (integer AS bigint) WITH INOUT", "42710"),
        ("DROP CAST (rational AS integer)", "42704"),
    ] {
        fail(&db, stmt, state);
    }
    check(
        &db,
        "SELECT count(*) AS v FROM pg_cast WHERE castsource='rational'::regtype",
        &Value::Int(0),
    );
    db.close().unwrap();
}

#[test]
fn binary_casts_decode_the_same_storage_with_the_destination_type() {
    let db = database();
    run(&db, "CREATE CAST (integer AS date) WITHOUT FUNCTION");
    run(&db, "CREATE CAST (date AS integer) WITHOUT FUNCTION");
    check(
        &db,
        "SELECT 1::date::text AS v",
        &Value::Str("2000-01-02".into()),
    );
    check(
        &db,
        "SELECT DATE '2000-01-03'::integer AS v",
        &Value::Int(2),
    );
    run(&db, "CREATE CAST (bytea AS text) WITHOUT FUNCTION");
    run(&db, "CREATE CAST (text AS bytea) WITHOUT FUNCTION");
    check(
        &db,
        "SELECT 'hello'::text::bytea AS v",
        &Value::Bytes(b"hello".to_vec()),
    );
    check(
        &db,
        r"SELECT '\x4869'::bytea::text AS v",
        &Value::Str("Hi".into()),
    );
    check(
        &db,
        "SELECT 'Hi'::text::bytea::text AS v",
        &Value::Str("Hi".into()),
    );
    check(
        &db,
        "SELECT decode('4869','hex')::text AS v",
        &Value::Str("Hi".into()),
    );
    run(&db, "CREATE TABLE bytes_to_read(b bytea)");
    run(
        &db,
        r"INSERT INTO bytes_to_read VALUES ('\x4869'), ('\x6869'), (NULL)",
    );
    check(
        &db,
        "SELECT count(*) AS v FROM bytes_to_read WHERE b::text = 'Hi'",
        &Value::Int(1),
    );
    check(
        &db,
        "SELECT b::text AS v FROM bytes_to_read WHERE b::text = 'Hi'",
        &Value::Str("Hi".into()),
    );
    check(
        &db,
        r"SELECT b::text AS v FROM (VALUES ('\x4869'::bytea)) x(b)",
        &Value::Str("Hi".into()),
    );
    run(&db, "CREATE CAST (bigint AS timestamp) WITHOUT FUNCTION");
    check(
        &db,
        "SELECT 1::bigint::timestamp::text AS v",
        &Value::Str("2000-01-01 00:00:00.000001".into()),
    );
}

#[test]
fn binary_casts_use_the_actual_payload_without_the_database_local_envelope() {
    let db = database();
    run(&db, "CREATE CAST (rational AS bytea) WITHOUT FUNCTION");
    run(&db, "CREATE CAST (bytea AS rational) WITHOUT FUNCTION");
    run(&db, "CREATE TABLE corpus (original rational)");
    run(&db, "INSERT INTO corpus VALUES ('9/6')");
    let result = db
        .sql("SELECT original::bytea AS raw FROM corpus", &[])
        .unwrap();
    let Value::Bytes(bytes) = &result.rows[0]["raw"] else {
        panic!("expected binary storage bytes");
    };
    assert_eq!(super::components(bytes).unwrap(), ("3", "2"));
    check(
        &db,
        "SELECT original::bytea::rational::text AS v FROM corpus",
        &Value::Str("3/2".into()),
    );
    fail(&db, r"SELECT '\x00'::bytea::rational", "22P02");
}
