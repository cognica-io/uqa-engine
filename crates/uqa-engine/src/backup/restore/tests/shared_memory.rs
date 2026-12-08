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
fn restores_shared_memory_view_definitions_and_execute_grants(#[case] provider: Provider) {
    let (old, new) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE ROLE kept; CREATE ROLE removed; CREATE ROLE added;
                CREATE VIEW memory_probe AS SELECT name,off,size FROM pg_catalog.pg_shmem_allocations;
                CREATE VIEW numa_probe AS SELECT pg_catalog.pg_numa_available() AS available;
                GRANT SELECT ON memory_probe,numa_probe TO kept,removed,added;
                GRANT SELECT ON pg_catalog.pg_shmem_allocations TO kept,removed;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_shmem_allocations() TO kept,removed", &[]).unwrap();
        },
        |db| {
            db.sql(
                "REVOKE SELECT ON pg_catalog.pg_shmem_allocations FROM removed;
                REVOKE EXECUTE ON FUNCTION pg_catalog.pg_get_shmem_allocations() FROM removed;
                GRANT SELECT ON pg_catalog.pg_shmem_allocations TO added;
                GRANT EXECUTE ON FUNCTION pg_catalog.pg_get_shmem_allocations() TO added",
                &[],
            )
            .unwrap();
        },
        |db| {
            ["kept","removed","added"].map(|role| {
                db.sql(&format!("SET ROLE {role}"), &[]).unwrap();
                let permissions = db.sql("SELECT has_table_privilege('pg_catalog.pg_shmem_allocations','SELECT') AS view_read,
                    has_function_privilege('pg_catalog.pg_get_shmem_allocations()','EXECUTE') AS execute", &[]).unwrap();
                let allowed = permissions.rows[0]["execute"] == Value::Bool(true);
                assert_eq!(permissions.rows[0]["view_read"], Value::Bool(allowed));
                let rows = db.sql("SELECT count(*) AS unused FROM memory_probe WHERE name IS NULL AND off IS NOT NULL", &[]);
                if allowed {
                    assert_eq!(rows.unwrap().rows[0]["unused"], Value::Int(1));
                } else {
                    assert_eq!(rows.unwrap_err().sqlstate(), Some("42501"));
                }
                let capability = db.sql("SELECT available FROM numa_probe", &[]).unwrap();
                assert_eq!(capability.rows[0]["available"], Value::Bool(uqa_storage::numa::available()));
                db.sql("RESET ROLE", &[]).unwrap();
                allowed
            })
        },
    );
    assert_eq!(old, [true, true, false]);
    assert_eq!(new, [true, false, true]);
}
