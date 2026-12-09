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
fn restores_active_io_view_dependencies_and_separate_procedure_grants(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added;
                 CREATE VIEW active_file_requests AS SELECT pid, io_id, state FROM pg_catalog.pg_aios;
                 CREATE VIEW prior_file_requests AS SELECT io_generation FROM pg_catalog.pg_get_aios();
                 GRANT SELECT ON active_file_requests TO kept, removed, added;
                 GRANT SELECT ON pg_catalog.pg_aios TO kept, removed;
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_aios() TO kept, removed",
                &[],
            ).unwrap();
        },
        |db| {
            db.sql(
                "DROP VIEW prior_file_requests;
                 CREATE VIEW file_request_ranges AS SELECT off, length FROM pg_catalog.pg_get_aios();
                 REVOKE SELECT ON pg_catalog.pg_aios FROM removed;
                 REVOKE EXECUTE ON FUNCTION pg_catalog.pg_get_aios() FROM removed;
                 GRANT SELECT ON pg_catalog.pg_aios TO added;
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_aios() TO added",
                &[],
            ).unwrap();
        },
        |db| {
            let views = db
                .sql(
                    "SELECT to_regclass('prior_file_requests') IS NOT NULL AS prior,
                        to_regclass('file_request_ranges') IS NOT NULL AS ranges",
                    &[],
                )
                .unwrap();
            let access = ["kept", "removed", "added"].map(|role| {
                db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
                let view = db.sql("SELECT count(*) AS n FROM pg_catalog.pg_aios", &[]);
                let function = db.sql("SELECT count(*) AS n FROM pg_catalog.pg_get_aios()", &[]);
                let stored = db.sql("SELECT count(*) AS n FROM active_file_requests", &[]);
                let accessible = view.is_ok();
                for result in [view, function, stored] {
                    if accessible {
                        assert_eq!(result.unwrap().rows[0]["n"], Value::Int(0));
                    } else {
                        assert_eq!(result.unwrap_err().sqlstate(), Some("42501"));
                    }
                }
                db.sql("RESET ROLE", &[]).unwrap();
                accessible
            });
            (
                views.rows[0]["prior"].clone(),
                views.rows[0]["ranges"].clone(),
                access,
            )
        },
    );
    assert_eq!(
        before,
        (Value::Bool(true), Value::Bool(false), [true, true, false])
    );
    assert_eq!(
        after,
        (Value::Bool(false), Value::Bool(true), [true, false, true])
    );
}
