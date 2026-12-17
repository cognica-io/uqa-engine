//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The host supplies the implementation. Only its logical package contract
//! participates in installation, transaction replay and backup.

use super::{compare_live_and_restored, execute, DatabaseStartup, Provider};
use crate::extensions::{
    ArtifactIdentity, ByteOutput, Deployment, ExtensionRegistryBuilder, ExtensionVersion,
    PackageManifest, RegistryLimits, SQLExtension, TextOutput, TypeCodec, TypeContext, TypeExport,
    TypeExportKey, TypeFormat, TypeIO, TypeImplementation, TypeLimits, TypeResult, UpdateScript,
};
use std::{
    num::NonZeroU32,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

mod migration;
mod models;

const PACKAGE: &str = "org.example.host";
const KEY: TypeExportKey = TypeExportKey(NonZeroU32::MIN);

struct Probe(Arc<AtomicUsize>);
impl TypeCodec for Probe {
    fn validate(&self, _: &TypeContext<'_>, bytes: &[u8]) -> TypeResult<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        str::from_utf8(bytes).map_err(|_| crate::extensions::TypeError::Invalid("encoding"))?;
        Ok(())
    }
    fn input(&self, _: &TypeContext<'_>, text: &str, out: &mut ByteOutput) -> TypeResult<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        out.write(text.as_bytes())
    }
    fn output(&self, _: &TypeContext<'_>, bytes: &[u8], out: &mut TextOutput) -> TypeResult<()> {
        self.0.fetch_add(1, Ordering::Relaxed);
        out.write(str::from_utf8(bytes).unwrap())
    }
}

fn startup(revision: &str, artifact: &[u8], calls: &Arc<AtomicUsize>) -> DatabaseStartup {
    with_model(revision, "1", artifact, calls)
}

fn with_model(
    revision: &str,
    model_revision: &str,
    artifact: &[u8],
    calls: &Arc<AtomicUsize>,
) -> DatabaseStartup {
    deployment(
        host_package(revision, model_revision),
        artifact,
        calls,
        Probe(Arc::clone(calls)),
    )
}

fn host_package(revision: &str, model_revision: &str) -> SQLExtension {
    let mut ext = SQLExtension::new("host_values", "a", "CREATE TABLE host_item(id int)");
    ext.models.push(models::descriptor(model_revision));
    let another = TypeExportKey(NonZeroU32::new(2).unwrap());
    ext.types.push(TypeExport {
        id: KEY,
        semantic_revision: revision.into(),
        domain: "UTF-8".into(),
        formats: vec![TypeFormat {
            number: NonZeroU32::MIN,
            maximum_bytes: 256,
        }],
        writable: NonZeroU32::MIN,
        io: TypeIO {
            input: "read_text".into(),
            output: "write_text".into(),
            receive: None,
            send: None,
        },
        limits: TypeLimits {
            memory_bytes: NonZeroU32::new(4096).unwrap(),
            text_bytes: 256,
            binary_bytes: None,
        },
    });
    let mut alternative = ext.types[0].clone();
    alternative.id = another;
    alternative.io.input = "other_input".into();
    alternative.io.output = "other_output".into();
    ext.types.push(alternative);
    ext.versions.push(ExtensionVersion {
        version: "b".into(),
        install: None,
        control: None,
    });
    ext.updates.push(UpdateScript {
        from: "a".into(),
        to: "b".into(),
        sql: "INSERT INTO host_item VALUES (1)".into(),
    });
    ext
}

fn deployment(
    ext: SQLExtension,
    artifact: &[u8],
    calls: &Arc<AtomicUsize>,
    alternative: impl TypeCodec + 'static,
) -> DatabaseStartup {
    let another = ext.types[1].id;
    let manifest = PackageManifest::new(PACKAGE, "a", vec![ext]);
    let digest = manifest
        .clone()
        .canonical_digest(RegistryLimits::default())
        .unwrap();
    let deployment = Deployment::new(PACKAGE, ArtifactIdentity::from_bytes(digest, artifact))
        .with_model(models::MODEL, Probe(Arc::clone(calls)))
        .unwrap()
        .with_type(KEY, TypeImplementation::new(Probe(Arc::clone(calls))))
        .unwrap()
        .with_type(another, TypeImplementation::new(alternative))
        .unwrap();
    let registry = ExtensionRegistryBuilder::default()
        .register(manifest)
        .unwrap()
        .deploy(deployment)
        .unwrap()
        .seal()
        .unwrap();
    DatabaseStartup::default().with_extensions(registry)
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn contract_changes_require_admission_before_running_any_codec(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("db");
    let calls = Arc::new(AtomicUsize::new(0));
    let db = provider.open_with_startup(&path, startup("1", b"original", &calls));
    execute(&db, "CREATE EXTENSION host_values");
    let original = db
        .database_startup()
        .extensions()
        .artifact(PACKAGE)
        .unwrap();
    drop(db);
    let error = provider
        .try_with_startup(&path, startup("2", b"original", &calls))
        .err()
        .unwrap();
    assert!(error.to_string().contains("extension"), "{error:?}");
    let db = provider.open_with_startup(&path, startup("1", b"compatible", &calls));
    let next = db
        .database_startup()
        .extensions()
        .artifact(PACKAGE)
        .unwrap();
    assert_eq!(original.contract, next.contract);
    assert_ne!(original.artifact, next.artifact);
    execute(&db, "DROP EXTENSION host_values");
    drop(db);
    drop(provider.open(&path));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[rstest::rstest]
fn full_and_incremental_installation_records_pin_the_selected_host(
    #[values(
        Provider::Memory,
        Provider::SQLiteNative,
        Provider::SQLiteKeyValue,
        Provider::Redb
    )]
    provider: Provider,
    #[values((None, "CREATE EXTENSION host_values",Some("a")),
    (Some("a"),"ALTER EXTENSION host_values UPDATE TO 'b'",Some("b")),
    (Some("a"),"DROP EXTENSION host_values",None))]
    cut: (Option<&str>, &str, Option<&str>),
) {
    let calls = Arc::new(AtomicUsize::new(0));
    let config = startup("1", b"same", &calls);
    let original = config.extensions().artifact(PACKAGE).unwrap();
    let (before, after) = compare_live_and_restored(
        provider,
        |path| {
            let db = provider.open_with_startup(path, config);
            if cut.0.is_some() {
                execute(&db, "CREATE EXTENSION host_values");
            }
            (db, ())
        },
        |db| {
            execute(db, cut.1);
        },
        |db, _| {
            let startup = db.database_startup();
            assert_eq!(startup.extensions().artifact(PACKAGE), Some(original));
            let selected = startup
                .extensions()
                .model_runtime(PACKAGE, models::MODEL)
                .unwrap();
            assert_eq!(selected.descriptor, &models::descriptor("1"));
            execute(
                db,
                "SELECT extversion FROM pg_extension WHERE extname = 'host_values'",
            )
            .into_iter()
            .next()
            .map(|row| row["extversion"].clone())
        },
    );
    let version = |v: &str| uqa_core::Value::Str(v.into());
    assert_eq!(before, cut.0.map(version));
    assert_eq!(after, cut.2.map(version));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn module_substitution_follows_schema_substitution_in_postgresql() {
    let mut ext = SQLExtension::new(
        "module_collision",
        "a",
        "CREATE TABLE @extschema@.host_item(id int)",
    );
    ext.control.module_pathname = Some("org.example.module".into());
    let registry = ExtensionRegistryBuilder::default()
        .register(PackageManifest::new("example.modules", "a", vec![ext]))
        .unwrap()
        .seal()
        .unwrap();
    let db = DatabaseStartup::default()
        .with_extensions(registry)
        .in_memory()
        .unwrap();
    execute(&db, r#"CREATE SCHEMA "MODULE_PATHNAME""#);
    let install = r#"CREATE EXTENSION module_collision SCHEMA "MODULE_PATHNAME""#;
    super::fails(&db, install, "3F000");
    execute(&db, r#"CREATE SCHEMA "org.example.module""#);
    execute(&db, install);
    let rows = execute(
        &db,
        "SELECT table_schema FROM information_schema.tables WHERE table_name='host_item'",
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["table_schema"],
        uqa_core::Value::Str("org.example.module".into())
    );
}

#[test]
fn install_and_update_substitute_the_selected_control_module_literally() {
    let mut ext = SQLExtension::new(
        "module_probe",
        "a",
        "CREATE TABLE modules (rev text, module text); INSERT INTO modules VALUES ('a','MODULE_PATHNAME:MODULE_PATHNAME')");
    ext.control.module_pathname = Some("org.example.module".into());
    for (from, to, module) in [("a", "b", Some("New.Mixed")), ("b", "c", None)] {
        let control = crate::extensions::ExtensionControl {
            module_pathname: module.map(str::to_owned),
            ..crate::extensions::ExtensionControl::default()
        };
        ext.versions.push(ExtensionVersion {
            version: to.into(),
            install: None,
            control: Some(control),
        });
        ext.updates.push(UpdateScript {
            from: from.into(),
            to: to.into(),
            sql: format!("INSERT INTO modules VALUES ('{to}','MODULE_PATHNAME')"),
        });
    }
    let registry = ExtensionRegistryBuilder::default()
        .register(PackageManifest::new("example.modules", "a", vec![ext]))
        .unwrap()
        .seal()
        .unwrap();
    let db = DatabaseStartup::default()
        .with_extensions(registry)
        .in_memory()
        .unwrap();
    execute(&db, "CREATE EXTENSION module_probe");
    execute(&db, "ALTER EXTENSION module_probe UPDATE TO 'c'");
    let rows = execute(&db, "SELECT module FROM modules ORDER BY rev");
    assert_eq!(rows.len(), 3);
    for (row, expected) in rows.iter().zip([
        "org.example.module:org.example.module",
        "New.Mixed",
        "MODULE_PATHNAME",
    ]) {
        assert_eq!(row["module"], uqa_core::Value::Str(expected.into()));
    }
}

mod functions;
