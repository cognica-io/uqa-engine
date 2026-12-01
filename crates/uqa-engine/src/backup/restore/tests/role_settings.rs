//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use uqa_core::Value;

#[test]
fn restored_memory_login_applies_the_defaults_from_each_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let repository = super::repository(&directory.path().join("repository"));
    let source = crate::Engine::new();
    source
        .sql(
            "ALTER ROLE ALL SET work_mem TO '5MB'; ALTER ROLE CURRENT_USER SET work_mem TO '8MB'",
            &[],
        )
        .unwrap();
    let full = super::capture(&source, &repository, None);
    source
        .sql("ALTER ROLE CURRENT_USER RESET work_mem", &[])
        .unwrap();
    let changed = super::capture(&source, &repository, Some(full.backup()));
    let setting = "SELECT setting,reset_val,source FROM pg_settings WHERE name='work_mem'";
    let existing = source.sql(setting, &[]).unwrap();
    assert_eq!(existing.rows[0]["source"], Value::Str("default".into()));
    drop(source);

    let control = super::StorageReadControl::with_limit(32 << 20);
    for (root, value, origin) in [(full, "8192", "user"), (changed, "5120", "global")] {
        let mut job = super::begin(&repository, root, &control);
        super::prepare(&mut job);
        let restored = job.publish().unwrap();
        let rows = restored.sql(setting, &[]).unwrap().rows;
        assert_eq!(rows.len(), 1);
        for (column, expected) in [("setting", value), ("reset_val", value), ("source", origin)] {
            assert_eq!(rows[0][column], Value::Str(expected.to_owned()), "{column}");
        }
        drop((restored, job));
        super::retire_ancestor(&repository, root, &control);
    }
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn role_defaults_preserve_updates_and_removals_across_incremental_restore(
    #[case] provider: Provider,
) {
    let ((before, initial_login), (after, changed_login)) = compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine
                .sql(
                    "CREATE ROLE saved_login LOGIN PASSWORD 'md500000000000000000000000000000000' VALID UNTIL '2035-06-07 12:00:00+00';
                        CREATE ROLE removed_login LOGIN;
                        ALTER DATABASE uqa SET work_mem TO '6MB';
                        ALTER ROLE saved_login SET work_mem TO '8MB';
                        ALTER ROLE saved_login SET application_name TO 'saved';
                        ALTER ROLE removed_login IN DATABASE uqa SET work_mem TO '9MB'",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            engine
                .sql(
                    "ALTER ROLE saved_login PASSWORD 'changed backup fixture' VALID UNTIL 'infinity';
                        ALTER DATABASE uqa RESET ALL;
                        ALTER ROLE saved_login RESET application_name;
                        ALTER ROLE saved_login SET work_mem TO '12MB';
                        ALTER ROLE saved_login IN DATABASE uqa SET work_mem TO '10MB';
                        DROP ROLE removed_login;
                        CREATE ROLE removed_login LOGIN",
                    &[],
                )
                .unwrap();
        },
        |engine| {
            let login = engine.sql("SELECT passwd, valuntil::text AS expires FROM pg_catalog.pg_shadow WHERE usename='saved_login'", &[]).unwrap().rows;
            let settings = engine.sql("SELECT CASE WHEN s.setdatabase=0 THEN '*' ELSE 'uqa' END AS db,
                                    coalesce(r.rolname::text,'*') AS role, s.setconfig::text AS config
                             FROM pg_catalog.pg_db_role_setting s
                             LEFT JOIN pg_catalog.pg_roles r ON r.oid=s.setrole
                             ORDER BY db, role", &[]).unwrap().rows;
            (settings, login)
        },
    );
    assert_eq!(
        initial_login[0]["passwd"],
        Value::Str("md500000000000000000000000000000000".into())
    );
    assert_eq!(
        initial_login[0]["expires"],
        Value::Str("2035-06-07 12:00:00+00".into())
    );
    assert!(
        matches!(&changed_login[0]["passwd"], Value::Str(secret) if secret.starts_with("SCRAM-SHA-256$4096:"))
    );
    assert_eq!(changed_login[0]["expires"], Value::Str("infinity".into()));
    let row = |role: &str, db: &str, config: &str| -> uqa_sql::ResultRow {
        [
            ("role".into(), Value::Str(role.into())),
            ("db".into(), Value::Str(db.into())),
            ("config".into(), Value::Str(config.into())),
        ]
        .into_iter()
        .collect()
    };
    assert_eq!(
        before,
        vec![
            row("saved_login", "*", "{work_mem=8MB,application_name=saved}"),
            row("*", "uqa", "{work_mem=6MB}"),
            row("removed_login", "uqa", "{work_mem=9MB}")
        ]
    );
    assert_eq!(
        after,
        vec![
            row("saved_login", "*", "{work_mem=12MB}"),
            row("saved_login", "uqa", "{work_mem=10MB}")
        ]
    );
}
