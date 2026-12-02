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
fn restored_subscription_attributes_preserve_default_and_replaced_privileges(
    #[case] provider: Provider,
) {
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql(
                "CREATE ROLE archive_reader;
                    GRANT SELECT (subconninfo) ON pg_catalog.pg_subscription TO archive_reader;
                    REVOKE SELECT (subname) ON pg_catalog.pg_subscription FROM PUBLIC",
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(
                "REVOKE SELECT (subconninfo) ON pg_catalog.pg_subscription FROM archive_reader;
                    GRANT SELECT (subname) ON pg_catalog.pg_subscription TO PUBLIC;
                    REVOKE SELECT (suborigin) ON pg_catalog.pg_subscription FROM PUBLIC",
                &[],
            )
            .unwrap();
        },
        |db| {
            let row = &db.sql("SELECT
                has_column_privilege('archive_reader','pg_catalog.pg_subscription','subconninfo','SELECT') AS connection,
                has_column_privilege('archive_reader','pg_catalog.pg_subscription','subname','SELECT') AS name,
                has_column_privilege('archive_reader','pg_catalog.pg_subscription','suborigin','SELECT') AS origin,
                has_column_privilege('archive_reader','pg_catalog.pg_subscription','subowner','SELECT') AS owner,
                has_table_privilege('archive_reader','pg_catalog.pg_subscription','SELECT') AS whole", &[]).unwrap().rows[0];
            ["connection", "name", "origin", "owner", "whole"].map(|column| row[column].clone())
        },
    );
    assert_eq!(initial, [true, false, true, true, false].map(Value::Bool));
    assert_eq!(changed, [false, true, false, true, false].map(Value::Bool));
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn incremental_images_keep_provider_and_subobject_identities(#[case] provider: Provider) {
    let query = "SELECT objoid,classoid,objsubid,objtype,objname,provider,label FROM pg_seclabels ORDER BY provider,objtype,objname";
    let (initial, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.register_security_label_provider("a:provider", |_| Ok(()))
                .unwrap();
            db.register_security_label_provider("second", |_| Ok(()))
                .unwrap();
            db.sql(
                r#"CREATE TABLE label_archive (id integer, note text); CREATE ROLE archive_reader;
                      SECURITY LABEL FOR "a:provider" ON TABLE label_archive IS 'v1';
                      SECURITY LABEL FOR "a:provider" ON COLUMN label_archive.note IS 'column';
                      SECURITY LABEL FOR second ON TABLE label_archive IS '';
                      SECURITY LABEL FOR second ON ROLE archive_reader IS 'shared'"#,
                &[],
            )
            .unwrap();
        },
        |db| {
            db.sql(r#"ALTER TABLE label_archive RENAME TO label_new;
                      ALTER TABLE label_new DROP COLUMN note; ALTER TABLE label_new ADD COLUMN note text;
                      SECURITY LABEL FOR "a:provider" ON TABLE label_new IS 'v2';
                      SECURITY LABEL FOR second ON TABLE label_new IS NULL;
                      SECURITY LABEL FOR second ON COLUMN label_new.note IS 'replacement';
                      ALTER ROLE archive_reader RENAME TO renamed_reader"#,&[]).unwrap();
        },
        |db| db.sql(query, &[]).unwrap().rows,
    );
    assert_eq!((initial.len(), changed.len()), (4, 3));
    assert_eq!(initial[0]["objtype"], Value::Str("column".into()));
    assert_eq!(initial[0]["objsubid"], Value::Int(2));
    assert_eq!(initial[1]["objoid"], changed[0]["objoid"]);
    assert_eq!(initial[1]["label"], Value::Str("v1".into()));
    assert_eq!(changed[0]["objname"], Value::Str("label_new".into()));
    assert_eq!(changed[0]["label"], Value::Str("v2".into()));
    assert_eq!(initial[0]["objoid"], changed[1]["objoid"]);
    assert_eq!(changed[1]["objtype"], Value::Str("column".into()));
    assert_eq!(changed[1]["objsubid"], Value::Int(3));
    assert_eq!(changed[1]["provider"], Value::Str("second".into()));
    assert_eq!(changed[1]["label"], Value::Str("replacement".into()));
    assert_eq!(initial[2]["objoid"], changed[2]["objoid"]);
    assert_eq!(changed[2]["objname"], Value::Str("renamed_reader".into()));
    assert_eq!(initial[3]["label"], Value::Str(String::new()));
}
