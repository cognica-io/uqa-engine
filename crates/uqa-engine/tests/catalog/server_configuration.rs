//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn configuration_views_and_function_permissions_match_postgresql(#[case] provider: usize) {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("configuration"));
    crate::pg18_oracle::verify(
        &db,
        include_str!("../../../../tests/parity/pg18/server_configuration.expected.json"),
    );
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn host_snapshots_are_shared_and_do_not_change_the_session(#[case] provider: usize) {
    use uqa_core::Value;
    use uqa_engine::{ServerConfiguration, ServerConfigurationFiles, ServerInstallation};

    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("files"));
    // Independent sessions require a persistent provider. The memory engine reads its own snapshot.
    let session = (provider != 0).then(|| db.new_session().unwrap());
    let peer = session.as_ref().unwrap_or(&db);
    peer.sql("SET application_name='client'", &[]).unwrap();
    let views = [
        ("pg_file_settings", "pg_show_all_file_settings"),
        ("pg_hba_file_rules", "pg_hba_file_rules"),
        ("pg_ident_file_mappings", "pg_ident_file_mappings"),
    ];
    for (view, _) in views {
        assert!(peer
            .sql(&format!("SELECT * FROM pg_catalog.{view}"), &[])
            .unwrap()
            .rows
            .is_empty());
    }
    let mut files = ServerConfigurationFiles::default();
    files.hba = Some("rules".into());
    files.settings = Some("settings".into());
    files.ident = Some("mapping".into());
    files.insert("rules", "local all all peer map=test");
    files.insert("mapping", "test local remote");
    let installation = ServerInstallation {
        binaries: Some("/opt/engine/bin".into()),
        ..ServerInstallation::default()
    };
    for setting in ["first", "second"] {
        files.insert("settings", format!("application_name='{setting}'"));
        db.set_server_configuration(
            ServerConfiguration::from_files(&installation, &files).unwrap(),
        );
        for (view, function) in views {
            let observed = peer
                .sql(&format!("SELECT * FROM pg_catalog.{view}"), &[])
                .unwrap();
            let direct = peer
                .sql(&format!("SELECT * FROM pg_catalog.{function}()"), &[])
                .unwrap();
            assert_eq!(observed.columns, direct.columns);
            assert_eq!(observed.rows.len(), 1);
            assert_eq!(observed.rows, direct.rows);
        }
        assert_eq!(
            peer.sql("SELECT setting FROM pg_file_settings", &[])
                .unwrap()
                .rows[0]["setting"],
            Value::Str(setting.into())
        );
        assert_eq!(
            peer.sql("SHOW application_name", &[]).unwrap().rows[0]["application_name"],
            Value::Str("client".into())
        );
        assert_eq!(
            peer.sql("SELECT setting FROM pg_config WHERE name='BINDIR'", &[])
                .unwrap()
                .rows[0]["setting"],
            Value::Str(installation.binaries.clone().unwrap())
        );
    }
}

#[rstest::rstest]
#[case::memory(0)]
#[case::sqlite_native(1)]
#[case::sqlite_kv(2)]
#[case::redb(3)]
fn file_settings_resolve_roles_when_the_view_is_read(#[case] provider: usize) {
    use uqa_core::Value;
    use uqa_engine::{ServerConfiguration, ServerConfigurationFiles, ServerInstallation};

    let directory = tempfile::tempdir().unwrap();
    let db = crate::open_test_provider(provider, &directory.path().join("roles"));
    let mut files = ServerConfigurationFiles::default();
    files.settings = Some("settings".into());
    files.insert(
        "settings",
        "role='audit_helper'\nsession_authorization='audit_helper'\n",
    );
    db.set_server_configuration(
        ServerConfiguration::from_files(&ServerInstallation::default(), &files).unwrap(),
    );
    let check = |exists| {
        let result = db
            .sql(
                "SELECT name, applied, error FROM pg_file_settings ORDER BY seqno",
                &[],
            )
            .unwrap();
        assert_eq!(result.rows.len(), 2);
        for (row, name) in result.rows.iter().zip(["role", "session_authorization"]) {
            assert_eq!(row["name"], Value::Str(name.into()));
            assert_eq!(row["applied"], Value::Bool(exists));
            assert_eq!(
                row["error"],
                if exists {
                    Value::Null
                } else {
                    Value::Str("setting could not be applied".into())
                }
            );
        }
    };
    check(false);
    db.sql("CREATE ROLE audit_helper", &[]).unwrap();
    check(true);
    db.sql("DROP ROLE audit_helper", &[]).unwrap();
    check(false);
}
