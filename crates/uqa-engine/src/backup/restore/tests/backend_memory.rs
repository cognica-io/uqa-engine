//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use std::{cell::OnceCell, sync::Arc};
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restores_context_view_and_function_privileges_with_fresh_session_memory(
    #[case] provider: Provider,
) {
    let source_session = OnceCell::new();
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source_session
                .set(Arc::downgrade(&db.session))
                .expect("one source connection");
            db.sql(
                "CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added;
                 CREATE VIEW saved_context_root AS
                     SELECT name,level,total_bytes=used_bytes+free_bytes AS balanced
                     FROM pg_catalog.pg_backend_memory_contexts WHERE level=1;
                 CREATE VIEW saved_context_function AS
                     SELECT name,path FROM pg_catalog.pg_get_backend_memory_contexts() WHERE level=1;
                 GRANT SELECT ON pg_catalog.pg_backend_memory_contexts TO kept,removed;
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_backend_memory_contexts() TO kept,removed",
                &[],
            ).unwrap();
            db.sql("PREPARE backup_context_before AS SELECT 1", &[])
                .unwrap();
        },
        |db| {
            db.sql(
                "REVOKE SELECT ON pg_catalog.pg_backend_memory_contexts FROM removed;
                 REVOKE EXECUTE ON FUNCTION pg_catalog.pg_get_backend_memory_contexts() FROM removed;
                 GRANT SELECT ON pg_catalog.pg_backend_memory_contexts TO added;
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_backend_memory_contexts() TO added;
                 DEALLOCATE backup_context_before",
                &[],
            ).unwrap();
            db.sql("PREPARE backup_context_after AS SELECT 2", &[])
                .unwrap();
        },
        |db| {
            let plans = db
                .sql(
                    "SELECT count(*) AS count FROM pg_catalog.pg_backend_memory_contexts
                 WHERE name='CachedPlanSource' AND ident LIKE 'PREPARE backup_context_%'",
                    &[],
                )
                .unwrap();
            let is_source = source_session
                .get()
                .expect("source connection")
                .ptr_eq(&Arc::downgrade(&db.session));
            assert_eq!(plans.rows[0]["count"], Value::Int(i64::from(is_source)));
            let root = db.sql(
                "SELECT v.name,v.level,v.balanced,f.path::text AS path FROM saved_context_root v
                 JOIN saved_context_function f ON f.name=v.name",
                &[],
            ).unwrap();
            assert_eq!(root.rows.len(), 1);
            assert_eq!(root.rows[0]["name"], Value::Str("TopMemoryContext".into()));
            assert_eq!(root.rows[0]["level"], Value::Int(1));
            assert_eq!(root.rows[0]["balanced"], Value::Bool(true));
            assert_eq!(root.rows[0]["path"], Value::Str("{1}".into()));
            ["kept","removed","added"].map(|role| {
                db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
                let view = db.sql("SELECT count(*) AS roots FROM pg_catalog.pg_backend_memory_contexts WHERE level=1", &[]);
                let function = db.sql("SELECT count(*) AS roots FROM pg_catalog.pg_get_backend_memory_contexts() WHERE level=1", &[]);
                let allowed = view.is_ok();
                for result in [view, function] {
                    if allowed {
                        assert_eq!(result.unwrap().rows[0]["roots"], Value::Int(1));
                    } else {
                        assert_eq!(result.unwrap_err().sqlstate(), Some("42501"));
                    }
                }
                db.sql("RESET ROLE", &[]).unwrap();
                allowed
            })
        },
    );
    assert_eq!(initial, [true, true, false]);
    assert_eq!(changed, [true, false, true]);
}
