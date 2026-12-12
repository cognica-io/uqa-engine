//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::compare_full_and_incremental_restores;
use crate::tests::providers::Provider;
use crate::{ServerConfiguration, ServerConfigurationFiles, ServerInstallation};
use uqa_core::Value;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn restore_configuration_access_and_rebind_host_files(#[case] provider: Provider) {
    let source = std::cell::Cell::new(false);
    let (before, after) = compare_full_and_incremental_restores(
        provider,
        |db| {
            source.set(true);
            db.sql(
                "CREATE ROLE file_observer;
                 CREATE VIEW observed_settings AS SELECT name,setting FROM pg_catalog.pg_file_settings;
                 GRANT SELECT ON pg_catalog.pg_file_settings,pg_catalog.pg_config TO file_observer;
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_show_all_file_settings(),pg_catalog.pg_config() TO file_observer",
                &[]
            ).unwrap();
            let mut files = ServerConfigurationFiles::default();
            files.settings = Some("host.conf".into());
            files.insert("host.conf", "application_name = 'initial'");
            db.set_server_configuration(
                ServerConfiguration::from_files(&ServerInstallation::default(), &files).unwrap(),
            );
        },
        |db| {
            source.set(true);
            db.sql(
                "REVOKE SELECT ON pg_catalog.pg_file_settings FROM file_observer;
                 REVOKE EXECUTE ON FUNCTION pg_catalog.pg_show_all_file_settings() FROM file_observer;
                 GRANT SELECT ON pg_catalog.pg_hba_file_rules TO file_observer;
                 GRANT EXECUTE ON FUNCTION pg_catalog.pg_hba_file_rules() TO file_observer;
                 CREATE OR REPLACE VIEW observed_settings AS SELECT name,setting,applied FROM pg_catalog.pg_file_settings",
                &[]
            ).unwrap();
        },
        |db| {
            let observed = db.sql("SELECT * FROM observed_settings", &[]).unwrap();
            // Restores see the destination host. Their next snapshot can be replaced independently of the ACLs.
            if source.take() {
                assert_eq!(observed.rows.len(), 1);
                assert_eq!(observed.rows[0]["setting"], Value::Str("initial".into()));
            } else {
                assert!(observed.rows.is_empty());
                let mut files = ServerConfigurationFiles::default();
                files.settings = Some("other.conf".into());
                files.insert("other.conf", "application_name = 'destination'");
                db.set_server_configuration(
                    ServerConfiguration::from_files(&ServerInstallation::default(), &files)
                        .unwrap(),
                );
                assert_eq!(
                    db.sql("SELECT setting FROM observed_settings", &[])
                        .unwrap()
                        .rows[0]["setting"],
                    Value::Str("destination".into())
                );
            }
            let access=db.sql(
                "SELECT has_table_privilege('file_observer','pg_file_settings','SELECT') AS old_view,
                        has_function_privilege('file_observer','pg_show_all_file_settings()','EXECUTE') AS old_function,
                        has_table_privilege('file_observer','pg_hba_file_rules','SELECT') AS new_view,
                        has_function_privilege('file_observer','pg_hba_file_rules()','EXECUTE') AS new_function,
                        has_table_privilege('file_observer','pg_config','SELECT') AS stable_view,
                        has_function_privilege('file_observer','pg_config()','EXECUTE') AS stable_function",
                &[]
            ).unwrap();
            (observed.columns, access.rows)
        },
    );
    assert_eq!(before.0, ["name", "setting"]);
    assert_eq!(after.0, ["name", "setting", "applied"]);
    for (observed, added) in [(&before, false), (&after, true)] {
        let row = &observed.1[0];
        for name in ["old_view", "old_function"] {
            assert_eq!(row[name], Value::Bool(!added));
        }
        for name in ["new_view", "new_function"] {
            assert_eq!(row[name], Value::Bool(added));
        }
        for name in ["stable_view", "stable_function"] {
            assert_eq!(row[name], Value::Bool(true));
        }
    }
}
