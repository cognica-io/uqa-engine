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
    with_install("CREATE TABLE package_log(v text)")
}

fn with_install(script: &str) -> DatabaseStartup {
    with_scripts(script, "INSERT INTO package_log VALUES ('Z--beta')")
}

fn with_scripts(script: &str, update: &str) -> DatabaseStartup {
    let mut extension = SQLExtension::new("Pack.test", "Z", script);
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
        sql: update.into(),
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

fn execute(db: &Engine, sql: &str) -> Vec<ResultRow> {
    db.sql(sql, &[])
        .unwrap_or_else(|e| panic!("{sql} failed: {e:?}"))
        .rows
}

fn fails(db: &Engine, sql: &str, state: &str) {
    let error = db.sql(sql, &[]).expect_err(sql);
    assert_eq!(error.sqlstate(), Some(state), "{sql}: {error:?}");
}

const INSTALL: &str = r#"CREATE EXTENSION "Pack.test""#;
const UNINSTALL: &str = r#"DROP EXTENSION "Pack.test""#;

fn installation(db: &Engine) -> Vec<ResultRow> {
    execute(db,"SELECT e.oid, e.extname, e.extversion, e.extowner, n.nspname, e.extrelocatable, e.extconfig, e.extcondition FROM pg_extension e JOIN pg_namespace n ON n.oid=e.extnamespace WHERE e.extname='Pack.test'")
}

fn members(db: &Engine) -> Vec<ResultRow> {
    execute(db,"SELECT classid,objid,objsubid FROM pg_depend WHERE refclassid='pg_extension'::regclass AND refobjid=(SELECT oid FROM pg_extension WHERE extname='Pack.test') AND deptype='e' ORDER BY classid,objid,objsubid")
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn extension_scripts_members_and_rollback(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = provider.open_with_startup(&path, configured());
    fails(&db, "CREATE EXTENSION absent", "0A000");
    fails(
        &db,
        r#"CREATE EXTENSION "Pack.test" VERSION 'missing'"#,
        "22023",
    );
    execute(&db, "BEGIN");
    execute(&db, INSTALL);
    assert_eq!(
        installation(&db)[0]["extversion"],
        Value::Str("beta".into())
    );
    execute(&db, "ROLLBACK");
    observed(&db);
    execute(&db, INSTALL);
    fails(&db, INSTALL, "42710");
    execute(
        &db,
        r#"CREATE EXTENSION IF NOT EXISTS "Pack.test" VERSION 'missing'"#,
    );
    assert_eq!(members(&db).len(), 3);
    assert_eq!(
        execute(&db, "SELECT v FROM package_log")[0]["v"],
        Value::Str("Z--beta".into())
    );
    execute(&db, "CREATE TABLE custom(x int)");
    execute(&db, r#"ALTER EXTENSION "Pack.test" ADD TABLE custom"#);
    assert_eq!(members(&db).len(), 6);
    fails(
        &db,
        r#"ALTER EXTENSION "Pack.test" ADD TABLE custom"#,
        "55000",
    );
    fails(&db, "DROP TABLE custom", "2BP01");
    execute(&db, r#"ALTER EXTENSION "Pack.test" DROP TABLE custom"#);
    assert_eq!(members(&db).len(), 3);
    execute(&db, "CREATE SCHEMA elsewhere");
    execute(&db, r#"ALTER EXTENSION "Pack.test" SET SCHEMA elsewhere"#);
    assert_eq!(
        installation(&db)[0]["nspname"],
        Value::Str("elsewhere".into())
    );
    assert_eq!(
        execute(&db, "SELECT v FROM elsewhere.package_log")[0]["v"],
        Value::Str("Z--beta".into())
    );
    execute(&db, UNINSTALL);
    assert!(installation(&db).is_empty());
    fails(&db, "SELECT * FROM elsewhere.package_log", "42P01");
    execute(&db, "SELECT * FROM custom");
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reopen_requires_the_installed_contract_without_replaying_it(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let db = provider.open_with_startup(&path, configured());
    execute(&db, INSTALL);
    let expected = (installation(&db), members(&db));
    drop(db);
    for startup in [DatabaseStartup::default(), with_install("SELECT 1")] {
        let error = provider
            .try_with_startup(&path, startup)
            .err()
            .expect("missing or incompatible installation must fail");
        assert!(error.to_string().contains("extension"), "{error:?}");
    }
    let db = provider.open_with_startup(&path, configured());
    assert_eq!((installation(&db), members(&db)), expected);
    assert_eq!(execute(&db, "SELECT v FROM package_log").len(), 1);
    execute(&db, UNINSTALL);
    drop(db);
    assert!(installation(&provider.open(&path)).is_empty());
}

#[test]
fn script_error_restores_namespace_data_and_session() {
    for (command, state) in [("SELECT 1 / 0", "22012"), ("COMMIT", "0A000")] {
        let db = with_install(&format!("CREATE TABLE package_log(v text); {command}"))
            .in_memory()
            .unwrap();
        let original = execute(&db, "SHOW search_path");
        execute(&db, "CREATE SCHEMA elsewhere");
        fails(
            &db,
            r#"CREATE EXTENSION "Pack.test" SCHEMA elsewhere"#,
            state,
        );
        assert_eq!(execute(&db, "SHOW search_path"), original);
        assert!(installation(&db).is_empty());
        fails(&db, "SELECT * FROM elsewhere.package_log", "42P01");
    }
}

#[derive(Clone, Copy)]
enum Change {
    Install,
    Update,
    Remove,
}

#[rstest::rstest]
fn installed_extension_matches_each_backup_cut(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values(Change::Install, Change::Update, Change::Remove)] change: Change,
) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, configured());
            match change {
                Change::Install => {}
                Change::Update => {
                    execute(&db, r#"CREATE EXTENSION "Pack.test" VERSION 'Z'"#);
                }
                Change::Remove => {
                    execute(&db, INSTALL);
                }
            }
            (db, ())
        },
        |db| {
            execute(
                db,
                match change {
                    Change::Install => INSTALL,
                    Change::Update => r#"ALTER EXTENSION "Pack.test" UPDATE"#,
                    Change::Remove => UNINSTALL,
                },
            );
        },
        |db, _| {
            let rows = installation(db);
            let content = if rows.is_empty() {
                assert_eq!(
                    execute(db, "SELECT to_regclass('package_log') AS relation")[0]["relation"],
                    Value::Null
                );
                Vec::new()
            } else {
                execute(db, "SELECT v FROM package_log ORDER BY v")
            };
            (rows, members(db), available(db), content)
        },
    );
    assert_ne!(before, after);
    if matches!(change, Change::Remove) {
        assert!(after.0.is_empty());
        assert!(after.1.is_empty());
    } else {
        assert_eq!(after.0[0]["extversion"], Value::Str("beta".into()));
        assert_eq!(after.1.len(), 3);
        assert_eq!(after.3[0]["v"], Value::Str("Z--beta".into()));
    }
}

fn dependencies() -> DatabaseStartup {
    let mut prerequisite = SQLExtension::new(
        "sample_dep",
        "first",
        include_str!("extensions/extension/sample_dep--first.sql"),
    );
    prerequisite.control.superuser = false;
    prerequisite.control.relocatable = true;
    let mut dependent = SQLExtension::new(
        "sample_ext",
        "one",
        include_str!("extensions/extension/sample_ext--one.sql"),
    );
    dependent.control.superuser = false;
    dependent.control.requires.push("sample_dep".into());
    dependent.control.no_relocate.push("sample_dep".into());
    dependent.control.comment = Some("Example SQL package".into());
    for (from, to, sql) in [
        (
            "one",
            "two",
            include_str!("extensions/extension/sample_ext--one--two.sql"),
        ),
        (
            "two",
            "broken",
            include_str!("extensions/extension/sample_ext--two--broken.sql"),
        ),
    ] {
        dependent.versions.push(ExtensionVersion {
            version: to.into(),
            install: None,
            control: None,
        });
        dependent.updates.push(UpdateScript {
            from: from.into(),
            to: to.into(),
            sql: sql.into(),
        });
    }
    let registry = ExtensionRegistryBuilder::default()
        .register(PackageManifest::new(
            "org.example.extensions",
            "first",
            vec![prerequisite, dependent],
        ))
        .unwrap()
        .seal()
        .unwrap();
    DatabaseStartup::default().with_extensions(registry)
}

#[test]
fn package_records_expose_declared_fields_and_directed_paths() {
    let db = dependencies().in_memory().unwrap();
    let available=execute(&db,"SELECT name,default_version,comment FROM pg_catalog.pg_available_extensions() WHERE name='sample_ext'");
    assert_eq!(
        available[0]["comment"],
        Value::Str("Example SQL package".into())
    );
    assert_eq!(available[0]["default_version"], Value::Str("one".into()));
    let versions=execute(&db,"SELECT name,version,requires::text AS deps FROM pg_available_extension_versions() WHERE name='sample_ext' ORDER BY version");
    assert_eq!(versions.len(), 3);
    assert!(versions
        .iter()
        .all(|r| r["deps"] == Value::Str("{sample_dep}".into())));
    let paths=execute(&db,"SELECT source,target,path FROM pg_extension_update_paths('sample_ext') ORDER BY source,target");
    assert_eq!(paths.len(), 6);
    let path = |from: &str, to: &str| {
        paths
            .iter()
            .find(|row| {
                row["source"] == Value::Str(from.into()) && row["target"] == Value::Str(to.into())
            })
            .unwrap()["path"]
            .clone()
    };
    assert_eq!(path("broken", "one"), Value::Null);
    assert_eq!(path("one", "broken"), Value::Str("one--two--broken".into()));
    fails(
        &db,
        "SELECT * FROM pg_extension_update_paths('missing')",
        "0A000",
    );
    fails(
        &db,
        "SELECT pg_extension_config_dump('pg_catalog.pg_class'::regclass,'')",
        "0A000",
    );
    assert_eq!(execute(&db,"SELECT obj_description(oid,'pg_extension') AS description FROM pg_extension WHERE extname='plpgsql'")[0]["description"],Value::Str("PL/pgSQL procedural language".into()));
}

fn sample_catalog(db: &Engine) -> Vec<ResultRow> {
    execute(db,"SELECT extname, extversion, extconfig::text AS ids, extcondition::text AS conditions, obj_description(oid,'pg_extension') AS description FROM pg_extension WHERE extname='sample_ext'")
}

const CASCADE_INSTALL: &str = r#"CREATE EXTENSION sample_ext SCHEMA "Space P" CASCADE"#;

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn cascade_configuration_schema_and_failed_update(#[case] provider: Provider) {
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, dependencies());
            execute(&db, r#"CREATE SCHEMA "Space P""#);
            let original = execute(&db, "SHOW search_path");
            fails(
                &db,
                r#"CREATE EXTENSION sample_ext SCHEMA "Space P""#,
                "42704",
            );
            execute(&db, CASCADE_INSTALL);
            assert_eq!(execute(&db, "SHOW search_path"), original);
            fails(&db, "DROP EXTENSION sample_dep", "2BP01");
            fails(&db, "ALTER EXTENSION sample_dep SET SCHEMA public", "0A000");
            (db, ())
        },
        |db| {
            execute(db, "ALTER EXTENSION sample_ext UPDATE TO 'two'");
            let updated = sample_catalog(db);
            fails(db, "ALTER EXTENSION sample_ext UPDATE TO 'broken'", "22012");
            assert_eq!(sample_catalog(db), updated);
        },
        |db, _| {
            let rows = sample_catalog(db);
            let data = if rows[0]["extversion"] == Value::Str("one".into()) {
                execute(db, r#"SELECT id AS v FROM "Space P".log"#)
            } else {
                execute(db, r#"SELECT n AS v FROM "Space P".final_log"#)
            };
            (rows, data)
        },
    );
    assert_eq!(before.1[0]["v"], Value::Int(7));
    assert_eq!(after.1[0]["v"], Value::Int(8));
    assert_eq!(
        before.0[0]["description"],
        Value::Str("Example SQL package".into())
    );
    assert_eq!(after.0[0]["extversion"], Value::Str("two".into()));
    assert_ne!(before.0[0]["ids"], Value::Null);
    assert_eq!(after.0[0]["ids"], before.0[0]["ids"]);
    assert_eq!(
        after.0[0]["conditions"],
        Value::Str(r#"{"WHERE id > 1"}"#.into())
    );
}

#[test]
fn detach_deletes_configuration_and_cascade_preserves_detached_table() {
    let db = dependencies().in_memory().unwrap();
    execute(&db, r#"CREATE SCHEMA "Space P""#);
    execute(&db, CASCADE_INSTALL);
    execute(
        &db,
        r#"ALTER EXTENSION sample_ext DROP TABLE "Space P".log"#,
    );
    execute(&db, "COMMENT ON EXTENSION sample_ext IS 'replacement'");
    let catalog = sample_catalog(&db);
    assert_eq!(catalog[0]["description"], Value::Str("replacement".into()));
    assert_eq!(catalog[0]["ids"], Value::Null);
    assert_eq!(catalog[0]["conditions"], Value::Null);
    execute(&db, "DROP EXTENSION sample_dep CASCADE");
    assert!(sample_catalog(&db).is_empty());
    assert_eq!(
        execute(&db, r#"SELECT id FROM "Space P".log"#)[0]["id"],
        Value::Int(7)
    );
}

#[test]
fn trusted_script_restores_caller_and_reassigns_extension_owner() {
    let mut trusted = SQLExtension::new(
        "role_probe",
        "one",
        "CREATE TABLE package_owner(installer name,executor name);
         INSERT INTO package_owner SELECT '@extowner@', current_user;",
    );
    trusted.control.trusted = true;
    let admin = SQLExtension::new("super_probe", "one", "SELECT 1");
    let registry = ExtensionRegistryBuilder::default()
        .register(PackageManifest::new(
            "org.example.roles",
            "one",
            vec![trusted, admin],
        ))
        .unwrap()
        .seal()
        .unwrap();
    let db = DatabaseStartup::default()
        .with_extensions(registry)
        .in_memory()
        .unwrap();
    let initial = execute(&db, "SELECT current_user AS executor")[0]["executor"].clone();
    execute(&db, "CREATE ROLE app_user");
    execute(&db, "SET ROLE app_user");
    fails(&db, "CREATE EXTENSION super_probe", "42501");
    fails(&db, "CREATE EXTENSION role_probe", "42501");
    execute(&db, "RESET ROLE");
    execute(&db, "GRANT CREATE ON DATABASE uqa TO app_user");
    execute(&db, "SET ROLE app_user");
    fails(&db, "CREATE EXTENSION super_probe", "42501");
    execute(&db, "CREATE EXTENSION role_probe");
    assert_eq!(
        execute(&db, "SELECT current_user AS actor")[0]["actor"],
        Value::Str("app_user".into())
    );
    execute(&db, "RESET ROLE");
    let row = &execute(&db, "SELECT installer,executor FROM package_owner")[0];
    assert_eq!(row["installer"], Value::Str("app_user".into()));
    assert_eq!(row["executor"], initial);
    let owner="SELECT rolname AS owner_name FROM pg_extension JOIN pg_roles ON extowner=pg_roles.oid WHERE extname='role_probe'";
    assert_eq!(
        execute(&db, owner)[0]["owner_name"],
        Value::Str("app_user".into())
    );
    execute(&db, "REASSIGN OWNED BY app_user TO CURRENT_USER");
    assert_eq!(execute(&db, owner)[0]["owner_name"], initial);
    execute(&db, "REVOKE CREATE ON DATABASE uqa FROM app_user");
    execute(&db, "DROP ROLE app_user");
    execute(&db, "DROP EXTENSION role_probe");
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn savepoint_rollback_restores_members(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("db"), configured());
    execute(&db, "BEGIN");
    execute(&db, INSTALL);
    execute(&db, "SAVEPOINT installed");
    execute(&db, UNINSTALL);
    assert!(installation(&db).is_empty());
    execute(&db, "ROLLBACK TO installed");
    assert_eq!(members(&db).len(), 3);
    execute(&db, "COMMIT");
    assert_eq!(members(&db).len(), 3);
    execute(&db, UNINSTALL);
    assert!(installation(&db).is_empty());
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn publication_is_private_until_commit(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open_with_startup(&directory.path().join("db"), configured());
    let peer = db.new_session().unwrap();
    execute(&db, "BEGIN");
    execute(&db, INSTALL);
    assert!(installation(&peer).is_empty());
    execute(&db, "COMMIT");
    assert_eq!(installation(&db), installation(&peer));
    assert_eq!(members(&peer).len(), 3);
    execute(&peer, UNINSTALL);
    assert!(installation(&db).is_empty());
}

#[rstest::rstest]
#[case::table(
    "CREATE TABLE custom(v integer)",
    "CREATE TABLE IF NOT EXISTS custom(v integer)",
    "SELECT count(*) AS n FROM custom",
    0
)]
#[case::sequence(
    "CREATE SEQUENCE custom",
    "CREATE SEQUENCE IF NOT EXISTS custom",
    "SELECT nextval('custom') AS n",
    1
)]
#[case::view(
    "CREATE VIEW custom AS SELECT 1 AS v",
    "CREATE OR REPLACE VIEW custom AS SELECT 2 AS v",
    "SELECT v AS n FROM custom",
    1
)]
#[case::function(
    "CREATE FUNCTION custom(integer) RETURNS integer LANGUAGE SQL AS 'SELECT 1'",
    "CREATE OR REPLACE FUNCTION custom(integer) RETURNS integer LANGUAGE SQL AS 'SELECT 2'",
    "SELECT custom(42) AS n",
    1
)]
fn scripts_cannot_replace_or_skip_a_nonmember(
    #[case] setup: &str,
    #[case] script: &str,
    #[case] query: &str,
    #[case] expected: i64,
) {
    let db = with_install(script).in_memory().unwrap();
    execute(&db, setup);
    fails(&db, r#"CREATE EXTENSION "Pack.test" VERSION 'Z'"#, "55000");
    assert_eq!(execute(&db, query)[0]["n"], Value::Int(expected));
    assert!(installation(&db).is_empty());
}

#[test]
fn replacement_uses_the_selected_member_signature_and_namespace() {
    let db = with_install(include_str!("extensions/extension/overload_probe--one.sql"))
        .in_memory()
        .unwrap();
    execute(&db, "CREATE SCHEMA elsewhere");
    execute(&db, "CREATE TABLE public.custom(v integer)");
    execute(
        &db,
        "CREATE FUNCTION elsewhere.custom(text) RETURNS integer LANGUAGE SQL AS 'SELECT 3'",
    );
    execute(
        &db,
        r#"CREATE EXTENSION "Pack.test" SCHEMA elsewhere VERSION 'Z'"#,
    );
    assert_eq!(
        execute(&db, "SELECT elsewhere.custom(42) AS n")[0]["n"],
        Value::Int(2)
    );
    assert_eq!(
        execute(&db, "SELECT elsewhere.custom('a'::text) AS n")[0]["n"],
        Value::Int(3)
    );
    execute(&db, r#"CREATE SCHEMA "new space""#);
    execute(
        &db,
        r#"CREATE FUNCTION "new space".custom(integer) RETURNS integer LANGUAGE SQL AS 'SELECT 4'"#,
    );
    let move_extension = r#"ALTER EXTENSION "Pack.test" SET SCHEMA "new space""#;
    fails(&db, move_extension, "42723");
    assert_eq!(
        execute(&db, "SELECT elsewhere.custom(42) AS n")[0]["n"],
        Value::Int(2)
    );
    execute(&db, r#"DROP FUNCTION "new space".custom(integer)"#);
    execute(&db, move_extension);
    assert_eq!(
        execute(&db, r#"SELECT "new space".custom(42) AS n"#)[0]["n"],
        Value::Int(2)
    );
    execute(&db, r#"SELECT v FROM "new space".custom"#);
    execute(&db, UNINSTALL);
    execute(&db, "SELECT v FROM public.custom");
    assert_eq!(
        execute(&db, "SELECT elsewhere.custom('a'::text) AS n")[0]["n"],
        Value::Int(3)
    );
}

#[test]
fn namespace_move_follows_selected_members_and_leaves_statistics_in_place() {
    let db = with_install(include_str!("extensions/extension/families_probe--one.sql"))
        .in_memory()
        .unwrap();
    execute(&db, "CREATE SCHEMA original");
    execute(&db, "CREATE SCHEMA destination");
    execute(
        &db,
        r#"CREATE EXTENSION "Pack.test" SCHEMA original VERSION 'Z'"#,
    );
    let before = members(&db);
    assert_eq!(before.len(), 13, "{before:?}");
    fails(
        &db,
        r#"ALTER EXTENSION "Pack.test" ADD STATISTICS original.palette_stats"#,
        "42P17",
    );
    execute(&db, r#"ALTER EXTENSION "Pack.test" SET SCHEMA destination"#);
    assert_eq!(members(&db), before);
    assert_eq!(
        execute(&db, "SELECT id FROM destination.palette_view")[0]["id"],
        Value::Int(17)
    );
    let names = execute(
        &db,
        "SELECT pg_describe_object(classid,objid,objsubid) AS object_name FROM pg_depend WHERE refclassid='pg_extension'::regclass AND refobjid=(SELECT oid FROM pg_extension WHERE extname='Pack.test') AND deptype='e'",
    );
    for row in names {
        assert!(
            matches!(&row["object_name"],Value::Str(value) if value.contains("destination.")),
            "{row:?}"
        );
    }
    assert_eq!(execute(&db,"SELECT nspname FROM pg_statistic_ext JOIN pg_namespace ON pg_namespace.oid=stxnamespace WHERE stxname='palette_stats'")[0]["nspname"],Value::Str("original".into()));
    execute(&db, UNINSTALL);
    assert!(execute(
        &db,
        "SELECT stxname FROM pg_statistic_ext WHERE stxname='palette_stats'"
    )
    .is_empty());
}

mod privileges;

#[test]
fn explicit_membership_binds_foreign_objects_transforms_collations_and_configurations() {
    let db = configured().in_memory().unwrap();
    for command in [
        "CREATE FOREIGN DATA WRAPPER registered_fdw",
        "CREATE SERVER host_source FOREIGN DATA WRAPPER registered_fdw",
        "CREATE TEXT SEARCH CONFIGURATION labels (COPY=pg_catalog.simple)",
        r#"CREATE COLLATION label_sort FROM "C""#,
        "CREATE TRANSFORM FOR integer LANGUAGE plpgsql (TO SQL WITH FUNCTION pg_catalog.int4recv(internal))",
        INSTALL,
    ]{
        execute(&db,command);
    }
    let before = members(&db);
    let objects = [
        "FOREIGN DATA WRAPPER registered_fdw",
        "SERVER host_source",
        "COLLATION label_sort",
        "TEXT SEARCH CONFIGURATION labels",
        "TRANSFORM FOR integer LANGUAGE plpgsql",
    ];
    for object in objects {
        execute(&db, &format!(r#"ALTER EXTENSION "Pack.test" ADD {object}"#));
    }
    assert_eq!(members(&db).len(), before.len() + objects.len());
    for object in objects.into_iter().rev() {
        execute(
            &db,
            &format!(r#"ALTER EXTENSION "Pack.test" DROP {object}"#),
        );
    }
    assert_eq!(members(&db), before);
    execute(&db, UNINSTALL);
    for object in objects.into_iter().rev() {
        execute(&db, &format!("DROP {object}"));
    }
}

#[test]
fn adding_a_range_to_an_extension_attaches_its_multirange_and_both_arrays() {
    let db = configured().in_memory().unwrap();
    execute(&db, INSTALL);
    let original = members(&db);
    execute(
        &db,
        include_str!("extensions/extension/range_probe--one.sql"),
    );
    execute(&db, r#"ALTER EXTENSION "Pack.test" ADD TYPE span"#);
    assert_eq!(members(&db).len(), original.len() + 4);
    execute(&db, r#"ALTER EXTENSION "Pack.test" DROP TYPE span"#);
    assert_eq!(members(&db), original);
    execute(&db, UNINSTALL);
    assert_eq!(
        execute(&db, "SELECT span(1,4)::text AS bounds")[0]["bounds"],
        Value::Str("[1,4)".into())
    );
}

#[test]
fn installing_a_range_also_owns_the_generated_constructors_and_cast() {
    let db = with_install(include_str!("extensions/extension/range_probe--one.sql"))
        .in_memory()
        .unwrap();
    execute(&db, r#"CREATE EXTENSION "Pack.test" VERSION 'Z'"#);
    let original = members(&db);
    assert_eq!(original.len(), 10, "{original:?}");
    execute(&db, "CREATE SCHEMA r");
    execute(&db, r#"ALTER EXTENSION "Pack.test" SET SCHEMA r"#);
    assert_eq!(members(&db), original);
    assert_eq!(
        execute(&db, "SELECT r.span(1,4)::text AS bounds")[0]["bounds"],
        Value::Str("[1,4)".into())
    );
    execute(&db, UNINSTALL);
    assert!(members(&db).is_empty());
}

mod deployment;
mod hash_keys;
mod index_support;
mod model_records;
mod operators;
mod ordered_keys;
