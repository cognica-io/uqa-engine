//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Import the captured `PostgreSQL` transform catalog through each image format before checking whether the destination has its language.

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
