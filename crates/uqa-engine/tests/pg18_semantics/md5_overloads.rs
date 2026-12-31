//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 `md5(text|bytea)` overload parity.

use super::*;
use uqa_engine::SQLParam;

#[test]
fn pg18_md5_preserves_text_and_bytea_overloads() {
    let eng = engine();
    assert_eq!(
        scalar(&eng, "SELECT md5('abc')"),
        Value::Str("900150983cd24fb0d6963f7d28e17f72".into())
    );
    assert_eq!(
        scalar(&eng, "SELECT md5(decode('00ff10', 'hex'))"),
        Value::Str("481e4551ec039aada760901cf52b1917".into())
    );
    for (sql, expected) in [
        ("SELECT pg_typeof(md5(NULL))", "text"),
        ("SELECT pg_typeof(md5(NULL::bytea))", "text"),
        ("SELECT pg_typeof(md5('abc'::varchar))", "text"),
        ("SELECT pg_typeof(md5('abc'::bpchar))", "text"),
        ("SELECT pg_typeof(md5('abc'::name))", "text"),
        ("SELECT pg_typeof(md5('a'::\"char\"))", "text"),
        (
            "SELECT pg_typeof(md5((SELECT decode('00ff10', 'hex'))))",
            "text",
        ),
    ] {
        assert_eq!(super::text(&eng, sql), expected, "{sql}");
    }
    assert_eq!(scalar(&eng, "SELECT md5(NULL)"), Value::Null);
    assert_eq!(scalar(&eng, "SELECT md5(NULL::bytea)"), Value::Null);
    assert_eq!(
        scalar(&eng, "SELECT pg_catalog.md5('abc')"),
        Value::Str("900150983cd24fb0d6963f7d28e17f72".into())
    );

    for (parameter, expected_hash) in [
        (
            Value::Str("abc".into()),
            Value::Str("900150983cd24fb0d6963f7d28e17f72".into()),
        ),
        (
            Value::Bytes(vec![0x00, 0xff, 0x10]),
            Value::Str("481e4551ec039aada760901cf52b1917".into()),
        ),
    ] {
        let result = eng
            .sql(
                "SELECT md5($1) AS value, pg_typeof(md5($1)) AS ty",
                &[SQLParam::Scalar(parameter)],
            )
            .unwrap();
        assert_eq!(result.rows[0]["value"], expected_hash);
        assert_eq!(result.rows[0]["ty"], Value::Int(25));
    }
    let unknown = eng
        .sql(
            "SELECT md5($1) AS value, pg_typeof(md5($1)) AS ty",
            &[SQLParam::Scalar(Value::Null)],
        )
        .unwrap();
    assert_eq!(unknown.rows[0]["value"], Value::Null);
    assert_eq!(unknown.rows[0]["ty"], Value::Int(25));
}

#[test]
fn pg18_md5_rejects_missing_overloads() {
    let eng = engine();
    for (sql, signature) in [
        ("SELECT md5()", "md5()"),
        ("SELECT md5(1)", "md5(integer)"),
        ("SELECT md5('abc', 'def')", "md5(unknown, unknown)"),
        ("SELECT md5(value => 'abc')", "md5(value => unknown)"),
        ("SELECT md5(ARRAY[1])", "md5(integer[])"),
        ("SELECT pg_catalog.md5(1)", "pg_catalog.md5(integer)"),
    ] {
        let error = eng.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42883"), "{sql}: {error}");
        assert_eq!(
            error.to_string(),
            format!("function {signature} does not exist"),
            "{sql}"
        );
    }
}

#[test]
fn pg18_md5_ranks_user_overloads_and_pg_catalog_search_order() {
    let eng = engine();
    for sql in [
        "CREATE SCHEMA md5_overload",
        "CREATE FUNCTION md5_overload.md5(value TEXT) RETURNS TEXT LANGUAGE SQL IMMUTABLE AS 'SELECT ''user-text'''",
        "CREATE FUNCTION md5_overload.md5(value VARCHAR) RETURNS TEXT LANGUAGE SQL IMMUTABLE AS 'SELECT ''user-varchar'''",
        "CREATE FUNCTION md5_overload.md5(value INTEGER) RETURNS TEXT LANGUAGE SQL IMMUTABLE AS 'SELECT ''user-int'''",
        "SET search_path = md5_overload, public",
    ] {
        eng.sql(sql, &[]).unwrap();
    }
    for (sql, expected) in [
        (
            "SELECT md5('abc'::text)",
            "900150983cd24fb0d6963f7d28e17f72",
        ),
        ("SELECT md5('abc'::varchar)", "user-varchar"),
        ("SELECT md5('abc')", "900150983cd24fb0d6963f7d28e17f72"),
        ("SELECT md5(1)", "user-int"),
        (
            "SELECT pg_catalog.md5('abc')",
            "900150983cd24fb0d6963f7d28e17f72",
        ),
        ("SELECT md5_overload.md5('abc')", "user-text"),
    ] {
        assert_eq!(super::text(&eng, sql), expected, "{sql}");
    }

    eng.sql("SET search_path = md5_overload, pg_catalog, public", &[])
        .unwrap();
    for (sql, expected) in [
        ("SELECT md5('abc'::text)", "user-text"),
        ("SELECT md5('abc'::varchar)", "user-varchar"),
        ("SELECT md5('abc')", "user-text"),
        ("SELECT md5(1)", "user-int"),
        (
            "SELECT md5(decode('00ff10', 'hex'))",
            "481e4551ec039aada760901cf52b1917",
        ),
    ] {
        assert_eq!(super::text(&eng, sql), expected, "{sql}");
    }
}

#[test]
fn pg18_set_returning_user_overload_uses_the_combined_stable_binding() {
    let eng = engine();
    for sql in [
        "CREATE SCHEMA md5_set",
        "CREATE FUNCTION md5_set.md5(value TEXT) RETURNS SETOF TEXT AS $$
         BEGIN
           RETURN NEXT 'set-1';
           RETURN NEXT 'set-2';
         END;
         $$ LANGUAGE plpgsql",
        "SET search_path = md5_set, pg_catalog, public",
    ] {
        eng.sql(sql, &[]).unwrap();
    }

    let user = eng
        .sql("SELECT md5('abc'::text) AS value ORDER BY value", &[])
        .unwrap();
    assert_eq!(user.rows.len(), 2);
    assert_eq!(user.rows[0]["value"], Value::Str("set-1".into()));
    assert_eq!(user.rows[1]["value"], Value::Str("set-2".into()));

    eng.sql("SET search_path = pg_catalog, md5_set, public", &[])
        .unwrap();
    assert_eq!(
        scalar(&eng, "SELECT md5('abc'::text)"),
        Value::Str("900150983cd24fb0d6963f7d28e17f72".into())
    );
}

#[test]
fn procedure_shadowing_is_rejected_after_builtin_candidate_selection() {
    let eng = engine();
    for sql in [
        "CREATE SCHEMA md5_procedure",
        "CREATE PROCEDURE md5_procedure.md5(value TEXT) AS $$ BEGIN NULL; END; $$ LANGUAGE plpgsql",
        "SET search_path = md5_procedure, pg_catalog, public",
    ] {
        eng.sql(sql, &[]).unwrap();
    }

    for (sql, signature) in [
        ("SELECT md5('abc'::text)", "md5(text)"),
        ("SELECT * FROM md5('abc'::text)", "md5(text)"),
        ("SELECT md5(value => 'abc'::text)", "md5(value => text)"),
        (
            "SELECT * FROM md5(value => 'abc'::text)",
            "md5(value => text)",
        ),
        (
            "SELECT md5_procedure.md5('abc'::text)",
            "md5_procedure.md5(text)",
        ),
    ] {
        let error = eng.sql(sql, &[]).unwrap_err();
        assert_eq!(error.sqlstate(), Some("42809"), "{sql}: {error}");
        assert_eq!(error.to_string(), format!("{signature} is a procedure"));
        let expected = u32::try_from(sql.find("md5").unwrap() + 1).unwrap();
        assert_eq!(error.position(), Some(expected), "{sql}");
        let uqa_sql::SQLError::Diagnostic { detail, hint, .. } = error.primary() else {
            panic!("expected separate PostgreSQL diagnostic fields: {sql}");
        };
        assert!(detail.is_none());
        assert_eq!(hint.as_deref(), Some("To call a procedure, use CALL."));
    }

    eng.sql("SET search_path = pg_catalog, md5_procedure, public", &[])
        .unwrap();
    assert_eq!(
        scalar(&eng, "SELECT md5('abc'::text)"),
        Value::Str("900150983cd24fb0d6963f7d28e17f72".into()),
    );
}
