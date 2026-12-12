//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Controlled `PostgreSQL` file snapshots. Compare every field, including arrays, warnings and NULLs.

use super::{
    ConfigurationView, ServerConfiguration, ServerConfigurationFiles, ServerInstallation, Value,
};
use serde_json::Value as JSON;
use std::path::Path;

fn scalar(value: &Value) -> JSON {
    match value {
        Value::Null => JSON::Null,
        Value::Int(n) => JSON::from(*n),
        Value::Bool(b) => JSON::Bool(*b),
        Value::Str(s) => JSON::String(s.clone()),
        Value::Array(a) => JSON::Array(a.elements().iter().map(scalar).collect()),
        other => panic!("unexpected file record value {other:?}"),
    }
}

#[test]
fn settings_and_authentication_records_match_postgresql() {
    let snapshots: Vec<JSON> = serde_json::from_str(include_str!(
        "../../../../../tests/parity/pg18/server_configuration_files.json"
    ))
    .unwrap();
    let mut differences = Vec::new();
    for (index, snapshot) in snapshots.iter().enumerate() {
        let directory = Path::new("/tmp/uqa-config-fixture/data");
        let inputs = snapshot["files"].as_object().unwrap();
        let mut files = ServerConfigurationFiles::default();
        let root = |name: &str| inputs.contains_key(name).then(|| directory.join(name));
        files.settings = root("postgresql.conf");
        files.hba = root("pg_hba.conf");
        files.ident = root("pg_ident.conf");
        for (name, text) in inputs {
            files.insert(directory.join(name), text.as_str().unwrap());
        }
        let config =
            ServerConfiguration::from_files(&ServerInstallation::default(), &files).unwrap();
        for (view, expected) in [
            ConfigurationView::FileSettings,
            ConfigurationView::HBAFileRules,
            ConfigurationView::IdentFileMappings,
        ]
        .into_iter()
        .zip(snapshot["expected"].as_array().unwrap())
        {
            let rows = config.rows(view, |role| {
                role == uqa_core::catalog_role::INITIAL_ROLE_NAME
            });
            let expected = expected.as_array().unwrap();
            if rows.indices().len() != expected.len() {
                differences.push(format!(
                    "snapshot {index} {view:?} {} rows instead of {}",
                    rows.indices().len(),
                    expected.len()
                ));
            }
            for (row, (values, reference)) in rows.iter().zip(expected).enumerate() {
                let names = view.fields().names;
                assert_eq!(values.len(), names.len());
                for (value, &name) in values.iter().zip(names) {
                    let actual = scalar(value);
                    if actual != reference[name] {
                        differences.push(format!(
                            "snapshot {index} {view:?} row {row} {name}: {actual} instead of {}",
                            reference[name]
                        ));
                    }
                }
            }
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

#[test]
fn file_roots_and_explicit_empty_directories_belong_to_the_host() {
    let mut files = ServerConfigurationFiles::default();
    files.settings = Some("config/root".into());
    assert!(ServerConfiguration::from_files(&ServerInstallation::default(), &files).is_err());
    files.add_directory("config/subdir");
    files.insert(
        "config/root",
        "include_dir 'subdir'\ninclude '../other.conf'\n",
    );
    files.insert("other.conf", "application_name='user supplied'\n");
    files.overrides = Some("config/overrides".into());
    files.insert("config/overrides", "application_name = 'override'\n");
    let config = ServerConfiguration::from_files(&ServerInstallation::default(), &files).unwrap();
    let rows = config.rows(ConfigurationView::FileSettings, |_| false);
    assert_eq!(rows.indices().len(), 2);
    assert_eq!(rows[0][0], Value::Str("other.conf".into()));
    assert_eq!(rows[1][0], Value::Str("config/overrides".into()));
    assert_eq!(rows[0][5], Value::Bool(false));
    assert_eq!(rows[1][4], Value::Str("override".into()));
    assert_eq!(rows[1][5], Value::Bool(true));
}

#[test]
fn malformed_authentication_fields_leave_subsequent_records_available() {
    let mut files = ServerConfigurationFiles::default();
    files.hba = Some("pg_hba.conf".into());
    files.insert(
        "pg_hba.conf",
        concat!(
            "host all all 192.0.2.1 bad-mask reject\n",
            "host all all all ldap ldapurl=ldap://directory/base?%2C\n",
            "host all all all ldap ldapurl=ldap://directory/base???bad%foo\n",
            "host all all all reject\n"
        ),
    );
    let config = ServerConfiguration::from_files(&ServerInstallation::default(), &files).unwrap();
    let rows = config.rows(ConfigurationView::HBAFileRules, |_| false);
    assert_eq!(rows.indices().len(), 4);
    for (row, prefix) in rows.iter().zip([
        "invalid IP mask \"bad-mask\": ",
        "could not parse LDAP URL",
        "could not parse LDAP URL",
    ]) {
        assert!(
            matches!(row.last(),Some(Value::Str(error)) if error.starts_with(prefix) && error.len()>prefix.len()),
            "{row:?}"
        );
    }
    assert_eq!(rows[3].last(), Some(&Value::Null));
}

#[test]
fn role_references_use_the_normalized_name_and_preserve_source_spelling() {
    let name = "a".repeat(crate::catalog::name::MAX_BYTES);
    let original = format!("{name}suffix");
    let mut files = ServerConfigurationFiles::default();
    files.settings = Some("settings".into());
    files.insert(
        "settings",
        format!("role='{original}'\nsession_authorization='{original}'\n"),
    );
    let config = ServerConfiguration::from_files(&ServerInstallation::default(), &files).unwrap();
    let rows = config.rows(ConfigurationView::FileSettings, |role| role == name);
    assert_eq!(rows.indices().len(), 2);
    for row in rows.iter() {
        let fields = ConfigurationView::FileSettings
            .fields()
            .names
            .iter()
            .copied()
            .zip(row)
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(fields["setting"], &Value::Str(original.clone()));
        assert_eq!(fields["applied"], &Value::Bool(true));
        assert_eq!(fields["error"], &Value::Null);
    }
}

#[test]
fn a_syntax_error_in_the_settings_file_cannot_mask_a_missing_override() {
    let mut files = ServerConfigurationFiles::default();
    files.settings = Some("settings".into());
    files.insert("settings", "work_mem = 'unterminated\n");
    files.overrides = Some("overrides".into());
    let installation = ServerInstallation::default();
    let error = ServerConfiguration::from_files(&installation, &files)
        .err()
        .expect("missing overrides");
    assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    assert!(error.to_string().contains("overrides"));
    files.insert("overrides", "work_mem='1MB'");
    let configuration = ServerConfiguration::from_files(&installation, &files).unwrap();
    let records = configuration.rows(ConfigurationView::FileSettings, |_| true);
    assert_eq!(records.indices().len(), 1);
    assert!(records
        .iter()
        .next()
        .unwrap()
        .contains(&Value::Str("syntax error".into())));
}
