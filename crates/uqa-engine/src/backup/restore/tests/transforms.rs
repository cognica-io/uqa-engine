//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Restore transforms with installed support routines and validate references to absent languages.

use super::{
    assert_unusable, capture, prepare, providers, repository, retire_ancestor, BackupRoot, Engine,
    LocalRepository, RestoreDestination, RestoreOptions, StorageReadControl,
};
use crate::tests::providers::Provider;
use std::sync::Arc;
use uqa_sql::catalog::transforms::{Transform, TransformKey, Transforms};
use uqa_storage::{
    backup::{
        BackupImageImportStep, BackupImageValidator, BackupImportLimits, BackupLease,
        BackupRestoreImporter, BackupResult, PersistentBackupTarget, RestoreDirectory,
    },
    mvcc::DatabaseRestore,
    PersistentStorageProvider,
};

type Row = [u32; 5];

const INSTALL: &str = "CREATE TRANSFORM FOR integer LANGUAGE plpgsql (
        FROM SQL WITH FUNCTION pg_catalog.textlike_support(internal),
        TO SQL WITH FUNCTION pg_catalog.int4recv(internal));
    CREATE FUNCTION saved_transform_identity(integer) RETURNS integer LANGUAGE plpgsql
        TRANSFORM FOR TYPE integer AS 'BEGIN RETURN $1; END'";

const REPLACE: &str = "CREATE OR REPLACE TRANSFORM FOR integer LANGUAGE plpgsql (
        TO SQL WITH FUNCTION pg_catalog.int4recv(internal))";

fn registered_transform(engine: &Engine) -> Vec<uqa_sql::ResultRow> {
    engine.sql(
        "SELECT t.oid,t.trftype,l.lanname,t.trffromsql::oid AS from_sql,t.trftosql::oid AS to_sql,
                d.deptype,saved_transform_identity(42) AS value
         FROM pg_transform t JOIN pg_language l ON l.oid=t.trflang
         JOIN pg_depend d ON d.refobjid=t.oid
         WHERE d.classid='pg_proc'::regclass AND d.refclassid='pg_transform'::regclass
             AND d.objid='saved_transform_identity(integer)'::regprocedure",
        &[],
    ).unwrap().rows
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_restores_activate_registered_transforms(#[case] provider: Provider) {
    use uqa_core::Value;

    let (before, after) = providers::compare_full_and_incremental_restores(
        provider,
        |engine| {
            engine.sql(INSTALL, &[]).unwrap();
        },
        |engine| {
            engine.sql(REPLACE, &[]).unwrap();
        },
        registered_transform,
    );
    assert_eq!(before.len(), 1);
    assert_eq!(after.len(), 1);
    assert_eq!(before[0]["from_sql"], Value::Int(1023));
    assert_eq!(after[0]["from_sql"], Value::Int(0));
    assert_eq!(before[0]["oid"], after[0]["oid"]);
    for rows in [&before, &after] {
        assert_eq!(rows[0]["to_sql"], Value::Int(2406));
        assert_eq!(rows[0]["trftype"], Value::Int(23));
        assert_eq!(rows[0]["lanname"], Value::Str("plpgsql".into()));
        assert_eq!(rows[0]["deptype"], Value::Str("n".into()));
        assert_eq!(rows[0]["value"], Value::Int(42));
    }
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn registered_transform_and_caller_survive_reopen(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("transforms");
    let source = provider.open(&path);
    source.sql(INSTALL, &[]).unwrap();
    let original = registered_transform(&source);
    assert_eq!(original.len(), 1);
    drop(source);
    let reopened = provider.open(&path);
    assert_eq!(registered_transform(&reopened), original);
    reopened
        .sql("DROP TRANSFORM FOR integer LANGUAGE plpgsql CASCADE", &[])
        .unwrap();
    drop(reopened);
    let reopened = provider.open(&path);
    assert!(reopened
        .sql("SELECT * FROM pg_transform", &[])
        .unwrap()
        .rows
        .is_empty());
    assert!(reopened
        .sql("SELECT saved_transform_identity(42)", &[])
        .is_err_and(|error| error.sqlstate() == Some("42883")));
}

fn check_rows(catalog: &Transforms, expected: Option<Row>) {
    let rows: Vec<_> = catalog
        .iter()
        .map(|(key, row)| row.catalog_oids(*key))
        .collect();
    assert_eq!(rows.as_slice(), expected.as_slice());
}

fn set_row(source: &Engine, key: TransformKey, fields: Option<Row>) {
    if let Some(catalog) = &source.storage.catalog {
        let name = format!("uqa.transform.v1:{}:{}", key.type_oid, key.language_oid);
        if let Some(fields) = fields {
            catalog
                .set_metadata(&name, &serde_json::to_string(&fields).unwrap())
                .unwrap();
        } else {
            catalog.delete_metadata(&name).unwrap();
        }
    } else {
        let mut transforms = source.durable.transforms.write();
        if let Some(fields) = fields {
            let (selected, row) = Transform::from_durable_oids(fields).unwrap();
            assert_eq!(selected, key);
            transforms.insert(key, row).unwrap();
        } else {
            transforms.remove(&key).unwrap();
        }
    }
}

struct Inspect<'a> {
    repository: &'a LocalRepository,
    target: Arc<dyn PersistentBackupTarget>,
    expected: Option<Row>,
}

impl BackupImageValidator for Inspect<'_> {
    fn validate(
        &mut self,
        provider: Arc<dyn PersistentStorageProvider>,
        control: &StorageReadControl,
    ) -> BackupResult<()> {
        let session = provider.open_session()?;
        let transforms = uqa_execution::catalog::transforms::persistence::restore(
            session.catalog.as_ref(),
            control.memory(),
        )?;
        check_rows(&transforms, self.expected);
        drop((session, transforms));
        Engine::from_persistent_provider(provider)?;
        Ok(())
    }
}

impl BackupRestoreImporter for Inspect<'_> {
    fn import(
        mut self,
        directory: &RestoreDirectory<'_>,
        lease: &BackupLease<'_>,
        request: DatabaseRestore,
        control: &StorageReadControl,
    ) -> BackupResult<()> {
        let owned = self
            .repository
            .open_backup(lease.root().backup(), control)?;
        let limits = BackupImportLimits {
            maximum_workspace_bytes: 32 << 20,
            maximum_value_bytes: 8 << 20,
        };
        let mut image = self
            .target
            .import(directory, owned, request, limits, control)?;
        while image.advance(4096)? == BackupImageImportStep::Pending {}
        image.validate(&mut self)
    }

    fn recover(
        self,
        _: &RestoreDirectory<'_>,
        _: &BackupLease<'_>,
        _: DatabaseRestore,
        _: &StorageReadControl,
    ) -> BackupResult<()> {
        panic!("each snapshot has a fresh destination");
    }
}

fn verify_root(
    provider: Provider,
    repository: &LocalRepository,
    root: BackupRoot,
    expected: Option<Row>,
) {
    let paths = tempfile::tempdir().unwrap();
    let control = StorageReadControl::with_limit(32 << 20);
    let missing = expected.map(|[oid, _, language, _, _]| {
        format!("stored transform {oid} references missing language {language}")
    });
    let private = paths.path().join("physical");
    if let RestoreDestination::Persistent { target, .. } =
        providers::destination(provider, &private)
    {
        let mut operation = repository
            .begin_restore(root.backup(), &private, &control)
            .unwrap();
        let result = operation.prepare(Inspect {
            repository,
            target,
            expected,
        });
        if let Some(reason) = &missing {
            let error = result.unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        } else {
            result.unwrap();
        }
        operation.cancel().unwrap();
    }
    let public = paths.path().join("restored");
    let mut job = Engine::new()
        .begin_restore(
            repository,
            root.backup(),
            providers::destination(provider, &public),
            RestoreOptions::new(32 << 20, 8 << 20),
            &control,
        )
        .unwrap();
    if matches!(provider, Provider::Memory) {
        loop {
            if let super::super::State::Validating(engine, ..) = &job.state {
                check_rows(&engine.durable.transforms.read(), expected);
                break;
            }
            let phase = job.advance(4096).unwrap();
            assert!(
                matches!(
                    phase,
                    super::super::RestorePhase::Reading | super::super::RestorePhase::Validating
                ),
                "{phase:?}"
            );
        }
    }
    if let Some(reason) = missing {
        assert_unusable(job, &reason);
        assert!(!public.exists());
    } else {
        prepare(&mut job);
        let engine = job.publish().unwrap();
        assert!(engine
            .sql("SELECT * FROM pg_catalog.pg_transform", &[])
            .unwrap()
            .rows
            .is_empty());
        drop((engine, job));
    }
    assert_eq!(control.memory().used(), 0);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn full_and_incremental_images_preserve_postgresql_transform_rows_before_language_admission(
    #[case] provider: Provider,
) {
    #[derive(serde::Deserialize)]
    struct Reference {
        snapshots: Vec<Snapshot>,
    }
    #[derive(serde::Deserialize)]
    struct Snapshot {
        name: String,
        rows: Vec<Row>,
    }
    let reference: Reference = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/parity/pg18/registered_transform_catalog_rows.json"
    )))
    .unwrap();
    let row = |name: &str| {
        reference
            .snapshots
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .rows
            .first()
            .copied()
    };
    let [_, ty, lang, _, _] = row("registered").unwrap();
    let key = TransformKey::new(ty, lang).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let repository = repository(&directory.path().join("repository"));
    let source = provider.open(&directory.path().join("source"));
    // The fixture's PL/Python language is absent. A SQL transaction cannot open its persistent catalog.
    let capture_rows = |parent| match &source.storage.provider {
        Some(storage) => providers::capture_provider_since(storage.as_ref(), &repository, parent),
        None => capture(&source, &repository, parent),
    };
    let control = StorageReadControl::with_limit(32 << 20);
    let mut parent: Option<BackupRoot> = None;
    let mut previous = None;
    for name in [
        "empty",
        "registered",
        "registered",
        "from_sql",
        "to_sql",
        "cascade",
    ] {
        let expected = row(name);
        if previous != expected {
            set_row(&source, key, expected);
        }
        let next = capture_rows(parent.map(BackupRoot::backup));
        if let Some(root) = parent {
            retire_ancestor(&repository, root, &control);
            let full = capture_rows(None);
            verify_root(provider, &repository, full, expected);
            retire_ancestor(&repository, full, &control);
        }
        verify_root(provider, &repository, next, expected);
        parent = Some(next);
        previous = expected;
    }
}
