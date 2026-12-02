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
fn restore_preserves_original_roles_and_removal_of_the_database_description(
    #[case] provider: Provider,
) {
    let ((initial, initial_access), (changed, changed_access)) =
        compare_full_and_incremental_restores(
            provider,
            |db| {
                db.sql("CREATE ROLE comment_archive; CREATE ROLE comment_retired;
                COMMENT ON ROLE comment_archive IS 'original role'; COMMENT ON ROLE comment_retired IS 'retired role';
                COMMENT ON DATABASE uqa IS 'initial database'; COMMENT ON TABLESPACE pg_default IS 'initial tablespace'", &[]).unwrap();
            },
            |db| {
                db.sql(
                "ALTER ROLE comment_archive RENAME TO comment_renamed; CREATE ROLE comment_archive;
                COMMENT ON ROLE comment_archive IS 'replacement role'; DROP ROLE comment_retired;
                COMMENT ON DATABASE uqa IS NULL; COMMENT ON TABLESPACE pg_default IS '';
                COMMENT ON DATABASE template0 IS NULL; COMMENT ON DATABASE template1 IS 'archive template';
                REVOKE SELECT ON TABLE pg_catalog.pg_tablespace FROM PUBLIC",
                &[],
            )
            .unwrap();
            },
            |db| {
                let descriptions = db.sql(
                "SELECT objoid,classoid,description FROM pg_shdescription ORDER BY classoid,objoid",
                &[],
            )
            .unwrap()
            .rows;
                let access = db.sql("SELECT has_table_privilege('comment_archive','pg_catalog.pg_tablespace','SELECT') AS allowed", &[]).unwrap().rows;
                (descriptions, access)
            },
        );
    assert_eq!(initial.len(), 6);
    assert_eq!(changed.len(), 3);
    assert_eq!(initial_access[0]["allowed"], Value::Bool(true));
    assert_eq!(changed_access[0]["allowed"], Value::Bool(false));
    let oid = |rows: &[uqa_sql::ResultRow], text: &str| {
        rows.iter()
            .find(|row| row["description"] == Value::Str(text.into()))
            .map(|row| row["objoid"].clone())
    };
    let original = oid(&initial, "original role").unwrap();
    assert_eq!(oid(&changed, "original role"), Some(original.clone()));
    assert_ne!(oid(&changed, "replacement role").unwrap(), original);
    assert_eq!(oid(&initial, "initial database"), Some(Value::Int(5)));
    assert_eq!(oid(&initial, "initial tablespace"), Some(Value::Int(1663)));
    assert_eq!(oid(&changed, "archive template"), Some(Value::Int(1)));
    assert_eq!(
        oid(&initial, "unmodifiable empty database"),
        Some(Value::Int(4))
    );
}
