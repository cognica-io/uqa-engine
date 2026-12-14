//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::tests::providers::Provider;

mod corruption;
mod preserved;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn quoted_type_privileges_follow_the_selected_overload_after_restore(#[case] provider: Provider) {
    let (before, after) = super::providers::compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                r#"CREATE ROLE report_reader;
                   CREATE SCHEMA "select";
                   SET search_path = "select", pg_catalog;
                   CREATE TYPE "integer" AS ENUM ('one');
                   CREATE FUNCTION pick("integer") RETURNS integer LANGUAGE SQL AS 'SELECT 1';
                   CREATE FUNCTION pick(integer) RETURNS integer LANGUAGE SQL AS 'SELECT 2';
                   REVOKE EXECUTE ON FUNCTION pick("integer") FROM PUBLIC;
                   REVOKE EXECUTE ON FUNCTION pg_catalog.pg_typeof("any") FROM PUBLIC;"#,
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                r#"GRANT EXECUTE ON FUNCTION "select".pick("select"."integer") TO report_reader;
                   REVOKE EXECUTE ON FUNCTION "select".pick(integer) FROM PUBLIC;
                   GRANT EXECUTE ON FUNCTION pg_catalog.pg_typeof(pg_catalog."any") TO report_reader;"#,
                &[],
            )
            .unwrap();
        },
        |db| {
            let result = db.sql(
                r#"SELECT has_function_privilege('report_reader', '"select".pick("select"."integer")', 'EXECUTE') AS named,
                          has_function_privilege('report_reader', '"select".pick(integer)', 'EXECUTE') AS builtin,
                          has_function_privilege('report_reader', 'pg_catalog.pg_typeof(pg_catalog."any")', 'EXECUTE') AS observer;"#,
                &[],
            ).unwrap();
            ["named", "builtin", "observer"].map(|key| result.rows[0][key].clone())
        },
    );
    assert_eq!(
        before,
        [Value::Bool(false), Value::Bool(true), Value::Bool(false)]
    );
    assert_eq!(
        after,
        [Value::Bool(true), Value::Bool(false), Value::Bool(true)]
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn routine_declaration_diagnostics_match_postgresql_with_eager_and_lazy_bodies(
    #[case] provider: Provider,
) {
    let reference: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../uqa-sql/src/routines/declaration/captured/tests/pg18.json"
    )))
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let engine = provider.open(&directory.path().join("declarations"));
    engine
        .sql(
            "CREATE DOMAIN declaration_int AS integer; CREATE DOMAIN declaration_ints AS integer[]",
            &[],
        )
        .unwrap();
    let cases = reference["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 66);
    for case in cases {
        engine.sql("BEGIN", &[]).unwrap();
        engine
            .sql(
                &format!(
                    "SET LOCAL check_function_bodies = {}",
                    case["mode"].as_str().unwrap()
                ),
                &[],
            )
            .unwrap();
        let result = engine.sql(case["sql"].as_str().unwrap(), &[]);
        let actual = match result {
            Ok(_) => serde_json::json!({"sqlstate": null, "message": null}),
            Err(error) => {
                serde_json::json!({"sqlstate": error.sqlstate(), "message": error.to_string()})
            }
        };
        assert_eq!(
            actual,
            serde_json::json!({"sqlstate": case["sqlstate"], "message": case["message"]}),
            "{provider:?}: {} {}",
            case["mode"],
            case["id"]
        );
        assert_eq!(engine.transaction_failed(), !case["sqlstate"].is_null());
        engine.sql("ROLLBACK", &[]).unwrap();
        assert!(!engine.transaction_failed());
        assert_eq!(engine.transaction_depth(), 0);
        assert!(!engine
            .durable
            .sql_user_functions
            .read()
            .contains_key("public.f"));
    }
}
