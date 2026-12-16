//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

mod casts;
mod operators;
mod ranges;

use super::*;
use uqa_core::{
    catalog_identity::DatabaseId,
    memory::{BudgetedVec, MemoryBudget},
    CancellationToken, Value,
};
use uqa_engine::extensions::{ExtensionFrame, ExtensionTypeIdentity, TypeRequest};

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

fn ty() -> ExtensionTypeIdentity {
    ExtensionTypeIdentity::new(DatabaseId::from_bytes([1; 16]), [2; 16]).unwrap()
}

fn check_oracle(mut check: impl FnMut(&str, &str)) {
    let oracle = include_str!("../../postgresql/reference.out");
    for row in oracle.lines() {
        let (encoded, expected) = row.split_once('|').unwrap();
        let bytes = (0..encoded.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16).unwrap())
            .collect::<Vec<_>>();
        let text = str::from_utf8(&bytes).unwrap();
        check(text, expected);
    }
}

#[test]
fn exact_text_uses_the_public_registration_and_host_codec() {
    let setup = registry().unwrap();
    let runtime = setup.type_runtime(PACKAGE, TYPE, ty()).unwrap();
    let memory = MemoryBudget::new(32 * 1024 * 1024);
    let token = CancellationToken::new();
    let request = TypeRequest {
        memory: &memory,
        cancellation: &token,
        typmod: None,
    };
    check_oracle(|text, expected| match runtime.input(request, text) {
        Ok(value) => {
            assert_eq!(
                &*runtime.output(request, &value).unwrap(),
                expected,
                "{text:?}"
            );
            assert_ne!(value.payload(), expected.as_bytes());
            let again = runtime.input(request, expected).unwrap();
            assert_eq!(again.payload(), value.payload());
        }
        Err(error) => {
            let error = error.into_sql(uqa_engine::extensions::TypeFunction::Input);
            assert_eq!(error.sqlstate(), Some(expected), "{text:?}: {error}");
        }
    });
    assert_eq!(memory.used(), 0);
}

#[test]
fn storage_reads_require_framed_reduced_integers() {
    let setup = registry().unwrap();
    let runtime = setup.type_runtime(PACKAGE, TYPE, ty()).unwrap();
    let memory = MemoryBudget::new(32 * 1024 * 1024);
    let token = CancellationToken::new();
    let request = TypeRequest {
        memory: &memory,
        cancellation: &token,
        typmod: None,
    };
    for payload in [
        &b"1/2"[..],
        b"\0\0\0\x012\0\0\0\x014",
        b"\0\0\0\x011\0\0\0\x010",
        b"\0\0\0\x010\0\0\0\x013",
        b"\0\0\0\x0201\0\0\0\x013",
        b"\0\0\0\x011\0\0\0\x02-3",
        b"\0\0\0\x011\0\0\0\x013!",
        b"\xff\xff\xff\xff",
    ] {
        let mut bytes = BudgetedVec::new(&memory);
        bytes.extend_from_slice(payload).unwrap();
        let frame = ExtensionFrame::encoded(runtime.layout(FORMAT).unwrap(), bytes).unwrap();
        assert!(runtime.decode(request, frame).is_err());
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn registration_and_sql_installation_have_distinct_lifetimes() {
    let registry = registry().unwrap();
    let artifact = registry.artifact(PACKAGE).unwrap();
    let engine = DatabaseStartup::default()
        .with_extensions(registry)
        .in_memory()
        .unwrap();
    let installed = || {
        engine
            .sql(
                "SELECT extversion FROM pg_extension WHERE extname='rational'",
                &[],
            )
            .unwrap()
            .rows
    };
    assert!(installed().is_empty());
    engine.sql("CREATE EXTENSION rational", &[]).unwrap();
    assert_eq!(
        installed()[0]["extversion"],
        uqa_core::Value::Str("1.0".into())
    );
    engine.sql("DROP EXTENSION rational", &[]).unwrap();
    assert!(installed().is_empty());
    assert_eq!(
        engine.database_startup().extensions().artifact(PACKAGE),
        Some(artifact)
    );
    engine.close().unwrap();
}

#[test]
fn installed_type_reads_the_reference_through_sql_and_stored_rows() {
    use uqa_sql::SQLParam::Scalar;

    let db = DatabaseStartup::default()
        .with_extensions(registry().unwrap())
        .in_memory()
        .unwrap();
    db.sql("CREATE EXTENSION rational", &[]).unwrap();
    db.sql(
        "CREATE TABLE fractions (id integer PRIMARY KEY, v rational)",
        &[],
    )
    .unwrap();
    let mut expected_rows = Vec::new();
    check_oracle(|input, expected| {
        let result = db.sql(
            "SELECT $1::text::rational::text AS value",
            &[Scalar(Value::Str(input.into()))],
        );
        match result {
            Err(e) => assert_eq!(e.sqlstate(), Some(expected), "{input:?}: {e}"),
            Ok(result) => {
                assert_eq!(
                    result.rows[0]["value"],
                    Value::Str(expected.into()),
                    "{input:?}"
                );
                let id = i64::try_from(expected_rows.len()).unwrap();
                db.sql(
                    "INSERT INTO fractions VALUES ($1, $2::text::rational)",
                    &[Scalar(Value::Int(id)), Scalar(Value::Str(input.into()))],
                )
                .unwrap();
                expected_rows.push(Value::Str(expected.into()));
            }
        }
    });
    let mut result = db
        .sql(
            "SELECT v, rational_out(v) AS rendered FROM fractions ORDER BY id",
            &[],
        )
        .unwrap();
    db.render_enum_labels(&mut result).unwrap();
    assert!(!expected_rows.is_empty());
    assert_eq!(result.rows.len(), expected_rows.len());
    for (row, expected) in result.rows.iter().zip(&expected_rows) {
        assert_eq!(&row["v"], expected);
        assert_eq!(&row["rendered"], expected);
    }
    let err = db.sql("DROP EXTENSION rational", &[]).unwrap_err();
    assert_eq!(err.sqlstate(), Some("2BP01"));
    db.sql("DROP TABLE fractions", &[]).unwrap();
    db.sql("DROP EXTENSION rational", &[]).unwrap();
    db.close().unwrap();
}

#[test]
fn opaque_fields_require_semantic_operators() {
    let db = DatabaseStartup::default()
        .with_extensions(registry().unwrap())
        .in_memory()
        .unwrap();
    db.sql("CREATE EXTENSION rational", &[]).unwrap();
    db.sql("CREATE TABLE f(v rational)", &[]).unwrap();
    db.sql("INSERT INTO f VALUES ('2/4'), ('3/6'), (NULL)", &[])
        .unwrap();
    let mut mismatches = Vec::new();
    for (expected, statements) in [
        (
            "42883",
            &[
                "SELECT v FROM f ORDER BY v",
                "SELECT DISTINCT v FROM f",
                "SELECT v, count(*) FROM f GROUP BY v",
                "SELECT v FROM f UNION SELECT v FROM f",
                "SELECT v FROM f WHERE v IN ('1/2', '2/3')",
                "SELECT v FROM f JOIN f g USING (v)",
                "SELECT v = v FROM f",
                "SELECT v < v FROM f",
                "SELECT v BETWEEN v AND v FROM f",
                "SELECT min(v) FROM f",
                "SELECT NULLIF(v,v) FROM f",
                "SELECT ARRAY['1/2'::rational] = ARRAY['1/2'::rational]",
                "SELECT ARRAY['1/2'::rational] < ARRAY['1/2'::rational]",
                "SELECT array_position(ARRAY['1/2'::rational], '1/2')",
                "SELECT '{}'::rational[] = '{}'::rational[]",
                "SELECT '{}'::rational[] < '{}'::rational[]",
                "SELECT '{1/2}'::rational[] < '{}'::rational[]",
                "SELECT '{NULL}'::rational[] = '{NULL}'::rational[]",
                "SELECT '{NULL}'::rational[] < '{NULL}'::rational[]",
                "SELECT ARRAY['2/4'::rational] @> ARRAY['2/4'::rational]",
                "SELECT ARRAY['2/4'::rational] <@ ARRAY['2/4'::rational]",
                "SELECT ARRAY['1/2'::rational] && ARRAY['2/4'::rational]",
                "SELECT DISTINCT ARRAY['2/4'::rational]",
                "SELECT ARRAY[ROW('1/2'::rational)] = ARRAY[ROW('1/2'::rational)]",
                "SELECT quote_ident('1/2'::rational)",
                "SELECT row_to_json('1/2'::rational)",
                "SELECT '1/2'::rational IS DISTINCT FROM '1/2'::rational",
            ][..],
        ),
        (
            "42704",
            &[
                "CREATE INDEX f_btree ON f(v)",
                "CREATE UNIQUE INDEX f_unique ON f(v)",
                "CREATE INDEX f_hash ON f USING hash(v)",
            ][..],
        ),
    ] {
        for &sql in statements {
            match db.sql(sql, &[]) {
                Err(error) if error.sqlstate() == Some(expected) => (),
                Err(error) => mismatches.push(format!("{sql}: {error:?}")),
                Ok(_) => mismatches.push(format!("{sql}: unexpectedly succeeded")),
            }
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    for sql in [
        "SELECT '1/2'::rational IS NOT DISTINCT FROM NULL AS v",
        "SELECT '{1/2}'::rational[] = '{}'::rational[] AS v",
    ] {
        let result = db.sql(sql, &[]).unwrap();
        assert_eq!(result.rows[0]["v"], uqa_core::Value::Bool(false), "{sql}");
    }
    db.close().unwrap();
}

#[test]
fn scalar_and_array_output_apply_the_same_rational_codec() {
    let db = DatabaseStartup::default()
        .with_extensions(registry().unwrap())
        .in_memory()
        .unwrap();
    db.sql("CREATE EXTENSION rational", &[]).unwrap();
    let mut failures = Vec::new();
    for (expr, expected) in [
        ("quote_nullable('2/4'::rational)", "'1/2'"),
        ("'2/4'::rational || '!'", "1/2!"),
        ("'2/4'::rational::varchar(2)", "1/"),
        ("concat('frac=', '2/4'::rational)", "frac=1/2"),
        ("format('%s', '2/4'::rational)", "1/2"),
        ("to_json('2/4'::rational)::text", "\"1/2\""),
        ("to_jsonb('2/4'::rational)::text", "\"1/2\""),
        (
            "array_to_json(ARRAY['2/4'::rational,'1/3'])::text",
            "[\"1/2\",\"1/3\"]",
        ),
        (
            "array_to_string(ARRAY['2/4'::rational, NULL, '1/3'::rational], '|', 'empty')",
            "1/2|empty|1/3",
        ),
    ] {
        match db.sql(&format!("SELECT {expr} AS rendered"), &[]) {
            Ok(result) if result.rows[0]["rendered"] == Value::Str(expected.to_owned()) => (),
            Ok(result) => failures.push(format!("{expr}: {:?}", result.rows[0]["rendered"])),
            Err(error) => failures.push(format!("{expr}: {error:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    db.close().unwrap();
}

fn printed(db: &uqa_engine::Engine, sql: &str, expected: &[Value]) {
    let result = db
        .sql(sql, &[])
        .unwrap_or_else(|error| panic!("{sql} {error:?}"));
    assert_eq!(result.rows.len(), expected.len(), "{sql}");
    for (row, value) in result.rows.iter().zip(expected) {
        assert_eq!(&row["printed"], value, "{sql}");
    }
}
