//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::{tests::providers::Provider, Engine};
use uqa_core::Value;
use uqa_execution::catalog::security::database_lifecycle::DATABASE_SECURITY_METADATA_KEY;
use uqa_sql::catalog::security::database::{stored::StoredSecurity, BoundDatabaseSecurity};
use uqa_sql::ResultRow;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn predefined_grants_and_revocations_survive_incremental_restore(#[case] provider: Provider) {
    let (before, after) = compare_full_and_incremental_restores(provider, setup, transfer, observe);
    for (row, original) in [(before, true), (after, false)] {
        assert_eq!(row["settings"], Value::Bool(true));
        for field in ["stats", "reads", "first_member", "first_schema"] {
            assert_eq!(row[field], Value::Bool(original), "{field}");
        }
        for field in ["writes", "second_member", "second_schema"] {
            assert_eq!(row[field], Value::Bool(!original), "{field}");
        }
        assert_eq!(
            row["owner"],
            Value::Str(
                if original {
                    "first_owner"
                } else {
                    "second_owner"
                }
                .into()
            )
        );
    }
}

fn setup(engine: &Engine) {
    engine
        .sql(
            "CREATE ROLE first_owner; CREATE ROLE second_owner; CREATE ROLE saved_observer;
         CREATE TABLE saved_data(id int); GRANT pg_monitor, pg_read_all_data TO saved_observer",
            &[],
        )
        .unwrap();
    // Start from a database owned by an ordinary role so that REASSIGN OWNED can transfer it.
    let current = engine.durable.database_security.snapshot();
    let mut database = current.as_ref().as_ref().clone();
    database.role_owner = engine.durable.roles.read()["first_owner"].identity();
    let authority = current.successor(&database).unwrap();
    if let Some(catalog) = &engine.storage.catalog {
        let text = catalog
            .get_metadata(DATABASE_SECURITY_METADATA_KEY)
            .unwrap()
            .unwrap();
        let mut stored: StoredSecurity<BoundDatabaseSecurity> =
            serde_json::from_str(&text).unwrap();
        stored.security = database;
        catalog
            .set_metadata(
                DATABASE_SECURITY_METADATA_KEY,
                &serde_json::to_string(&stored).unwrap(),
            )
            .unwrap();
    }
    *engine.durable.database_security.write() = authority;
    engine.note_catalog_registry_changed();
}

fn transfer(engine: &Engine) {
    let original = observe(engine);
    engine
        .sql("BEGIN; REASSIGN OWNED BY first_owner TO second_owner", &[])
        .unwrap();
    let transferred = observe(engine);
    assert_eq!(transferred["first_member"], Value::Bool(false));
    assert_eq!(transferred["second_member"], Value::Bool(true));
    engine.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(observe(engine), original);
    engine.sql(
        "REASSIGN OWNED BY first_owner TO second_owner; REVOKE pg_read_all_stats FROM pg_monitor;
         REVOKE pg_read_all_data FROM saved_observer; GRANT pg_write_all_data TO saved_observer",
        &[],
    ).unwrap();
}

fn observe(engine: &Engine) -> ResultRow {
    let result = engine.sql(
        "SELECT pg_has_role('saved_observer','pg_read_all_stats','USAGE') AS stats,
                pg_has_role('saved_observer','pg_read_all_settings','USAGE') AS settings,
                has_table_privilege('saved_observer','saved_data','SELECT') AS reads,
                has_table_privilege('saved_observer','saved_data','INSERT') AS writes,
                pg_has_role('first_owner','pg_database_owner','USAGE') AS first_member,
                pg_has_role('second_owner','pg_database_owner','USAGE') AS second_member,
                has_schema_privilege('first_owner','public','CREATE') AS first_schema,
                has_schema_privilege('second_owner','public','CREATE') AS second_schema,
                pg_get_userbyid(datdba)::text AS owner FROM pg_catalog.pg_database WHERE datname=current_database()",
        &[],
    ).unwrap();
    assert_eq!(result.rows.len(), 1);
    result.rows.into_iter().next().unwrap()
}
