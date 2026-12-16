//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Registered SQL packages remain process-local at every restore boundary.

use super::providers::compare_live_and_restored;
use crate::{
    extensions::{
        ExtensionRegistryBuilder, ExtensionVersion, PackageManifest, SQLExtension, UpdateScript,
    },
    tests::providers::Provider,
    DatabaseStartup, Engine,
};
use uqa_core::Value;
use uqa_sql::ResultRow;

fn configured() -> DatabaseStartup {
    let mut extension = SQLExtension::new("Pack.test", "Z", "CREATE TABLE package_log(v text)");
    extension.control.requires.push("plpgsql".into());
    extension.control.superuser = false;
    extension.control.relocatable = true;
    extension.control.comment = Some("Test package".into());
    extension.default_version = "beta".into();
    extension.versions.push(ExtensionVersion {
        version: "beta".into(),
        install: None,
        control: None,
    });
    extension.updates.push(UpdateScript {
        from: "Z".into(),
        to: "beta".into(),
        sql: "INSERT INTO package_log VALUES ('Z--beta')".into(),
    });
    let registry = ExtensionRegistryBuilder::default()
        .register(PackageManifest::new(
            "org.example.pack",
            "first",
            vec![extension],
        ))
        .unwrap()
        .seal()
        .unwrap();
    DatabaseStartup::default().with_extensions(registry)
}

fn available(engine: &Engine) -> Vec<ResultRow> {
    engine.sql("SELECT name, default_version, installed_version, comment FROM pg_available_extensions WHERE name='Pack.test'", &[]).unwrap().rows
}

fn observed(engine: &Engine) -> Vec<ResultRow> {
    let rows = available(engine);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["default_version"], Value::Str("beta".into()));
    assert_eq!(rows[0]["comment"], Value::Str("Test package".into()));
    assert_eq!(rows[0]["installed_version"], Value::Null);
    let versions = engine.sql("SELECT version,installed,superuser,trusted,relocatable,schema,requires::text AS prereqs FROM pg_available_extension_versions WHERE name='Pack.test' ORDER BY version", &[]).unwrap().rows;
    assert_eq!(versions.len(), 2);
    for (row, version) in versions.iter().zip(["Z", "beta"]) {
        assert_eq!(row["version"], Value::Str(version.into()));
        for key in ["installed", "superuser", "trusted"] {
            assert_eq!(row[key], Value::Bool(false));
        }
        assert_eq!(row["relocatable"], Value::Bool(true));
        assert_eq!(row["schema"], Value::Null);
        assert_eq!(row["prereqs"], Value::Str("{plpgsql}".into()));
    }
    assert!(engine
        .sql(
            "SELECT extname FROM pg_extension WHERE extname='Pack.test'",
            &[]
        )
        .unwrap()
        .rows
        .is_empty());
    assert_eq!(
        engine
            .sql("SELECT to_regclass('package_log') AS relation", &[])
            .unwrap()
            .rows[0]["relation"],
        Value::Null
    );
    rows
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn registered_scripts_are_neither_installed_nor_saved_on_open(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = provider.open_with_startup(&path, configured());
    let peer = db.new_session().unwrap();
    let expected = observed(&db);
    drop(db);
    assert_eq!(observed(&peer), expected);
    drop(peer);
    assert!(available(&provider.open(&path)).is_empty());
    assert_eq!(
        observed(&provider.open_with_startup(&path, configured())),
        expected
    );
}

#[test]
fn encrypted_open_uses_the_same_sealed_registry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("encrypted.db");
    let db = configured()
        .open_auto(&path, Some("extension key"))
        .unwrap();
    let expected = observed(&db);
    drop(db);
    let connection =
        uqa_storage_sqlite::ManagedConnection::open_encrypted(&path, "extension key").unwrap();
    assert_eq!(
        observed(&configured().open_with_connection(connection).unwrap()),
        expected
    );
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn configured_registry_survives_full_and_incremental_restore(#[case] provider: Provider) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            db.sql("CREATE TABLE marker(id integer)", &[]).unwrap();
            (db, ())
        },
        |db| {
            db.sql("INSERT INTO marker VALUES (1)", &[]).unwrap();
        },
        |db, _| {
            (
                observed(db),
                db.sql("SELECT id FROM marker", &[]).unwrap().rows,
            )
        },
    );
    assert_eq!(before.0, after.0);
    assert!(before.1.is_empty());
    assert_eq!(after.1[0]["id"], Value::Int(1));
}
