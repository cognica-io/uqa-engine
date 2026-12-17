//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native storage failures and fail-closed format metadata.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use redb::{backends::InMemoryBackend, StorageBackend};

use super::*;

mod backup_image;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod backup_import;
mod backup_metadata;
#[cfg(any(windows, all(unix, not(target_os = "emscripten"))))]
mod backup_restore;
mod catalog_names;
mod commit;
mod diskann;
mod identifiers;
mod metadata;
mod migration;
mod model_records;
mod occurrence_commits;
mod read;
mod receipts;
mod reclamation;
mod retained_handles;
mod serializable;
mod vector_spill;

fn remove_backup_metadata_for_predecessor(transaction: &WriteTransaction) {
    let format = read_u64(&transaction.open_table(METADATA).unwrap(), "format").unwrap();
    if format < 67 {
        let bodies = transaction.open_table(super::large_values::BODIES).unwrap();
        let mut versions = transaction.open_table(VERSIONS).unwrap();
        let references = versions
            .iter()
            .unwrap()
            .filter_map(|entry| {
                let (key, raw) = entry.unwrap();
                if raw.value().first() != Some(&2) {
                    return None;
                }
                let (name, revision) = key.value();
                let digest: &[u8; 32] = raw.value()[9..].try_into().unwrap();
                let payload = bodies.get(digest).unwrap().unwrap().value().to_vec();
                Some((name.to_vec(), revision, payload))
            })
            .collect::<Vec<_>>();
        for (name, revision, value) in references {
            versions
                .insert((name.as_slice(), revision), value.as_slice())
                .unwrap();
        }
        drop(bodies);
        transaction
            .delete_table(super::large_values::BODIES)
            .unwrap();
        transaction
            .delete_table(super::large_values::OWNERS)
            .unwrap();
    }
    if format < 66 {
        let current = transaction.open_table(HEADS).unwrap();
        let mut old = transaction.open_table(super::heads::LEGACY_HEADS).unwrap();
        let mut certificates = transaction
            .open_table(super::image_fingerprints::TABLE)
            .unwrap();
        let mut versions = transaction.open_table(VERSIONS).unwrap();
        for entry in current.iter().unwrap() {
            let (key, head) = entry.unwrap();
            let record = super::heads::RecordHead::decode(head.value()).unwrap();
            let revision = record.revision;
            if let Some(inline) = record.inline {
                versions.insert((key.value(), revision), inline).unwrap();
            }
            old.insert(key.value(), revision).unwrap();
            if format == 65 {
                if let Some(image) = record.history_certificate().unwrap() {
                    certificates
                        .insert((key.value(), revision), &image)
                        .unwrap();
                }
            }
        }
        drop(current);
        transaction.delete_table(HEADS).unwrap();
    }
    if format < 65 {
        transaction
            .delete_table(super::image_fingerprints::TABLE)
            .unwrap();
        transaction
            .open_table(METADATA)
            .unwrap()
            .remove(super::image_fingerprints::LEGACY_THROUGH)
            .unwrap();
    }
    if format >= 64 {
        return;
    }
    transaction
        .delete_table(super::backup_metadata::BIRTHS)
        .unwrap();
    transaction
        .delete_table(super::backup_metadata::HISTORY)
        .unwrap();
    transaction
        .open_table(METADATA)
        .unwrap()
        .remove(super::backup_metadata::EPOCH)
        .unwrap();
}

#[derive(Clone, Debug, Default)]
struct FaultBackend {
    storage: Arc<InMemoryBackend>,
    synced_image: Option<Arc<std::sync::Mutex<Vec<u8>>>>,
    fail_sync: Arc<AtomicBool>,
    read_bytes: Arc<AtomicUsize>,
    writes: Arc<AtomicUsize>,
    syncs: Arc<AtomicUsize>,
}

impl FaultBackend {
    fn write_counts(&self) -> (usize, usize) {
        (
            self.writes.load(Ordering::Relaxed),
            self.syncs.load(Ordering::Relaxed),
        )
    }
}

impl StorageBackend for FaultBackend {
    fn len(&self) -> io::Result<u64> {
        self.storage.len()
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        self.read_bytes.fetch_add(out.len(), Ordering::Relaxed);
        self.storage.read(offset, out)
    }
    fn set_len(&self, len: u64) -> io::Result<()> {
        self.storage.set_len(len)
    }
    fn write(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.storage.write(offset, bytes)
    }
    fn sync_data(&self) -> io::Result<()> {
        self.syncs.fetch_add(1, Ordering::Relaxed);
        if self.fail_sync.swap(false, Ordering::Relaxed) {
            Err(io::Error::other("injected synchronization failure"))
        } else {
            self.storage.sync_data()?;
            if let Some(image) = &self.synced_image {
                let mut image = image.lock().unwrap();
                image.resize(usize::try_from(self.storage.len()?).unwrap(), 0);
                self.storage.read(0, &mut image)?;
            }
            Ok(())
        }
    }
}

#[test]
fn failed_native_commit_reports_uncertainty_and_recovery_resolves_atomic_records() {
    let backend = FaultBackend::default();
    let control = StorageReadControl::with_limit(1 << 20);
    let prepared = PreparedRecordCommit::new(
        &[
            uqa_storage::mvcc::RecordWrite {
                key: b"a",
                expected: None,
                value: Some(b"one"),
            },
            uqa_storage::mvcc::RecordWrite {
                key: b"b",
                expected: None,
                value: Some(b"two"),
            },
        ],
        &control,
    )
    .unwrap();
    let id = {
        let database = Arc::new(
            Database::builder()
                .create_with_backend(backend.clone())
                .unwrap(),
        );
        let store = RedbRecordStore::new(database).unwrap();
        let id = store.allocate_transaction(&control).unwrap();
        backend.fail_sync.store(true, Ordering::Relaxed);
        assert!(
            matches!(store.commit(id, &prepared, &control), Err(CommitFailure::Indeterminate { transaction, .. }) if transaction == id)
        );
        assert!(!backend.fail_sync.load(Ordering::Relaxed));
        id
    };
    let database = Arc::new(Database::builder().create_with_backend(backend).unwrap());
    let store = RedbRecordStore::new(database).unwrap();
    let status = store.commit_status(id, &control).unwrap();
    let snapshot = store.snapshot(&control).unwrap();
    match status {
        CommitStatus::Pending => {
            assert!(snapshot.get(b"a", &control).unwrap().is_none());
            assert!(snapshot.get(b"b", &control).unwrap().is_none());
        }
        CommitStatus::Committed(receipt) => {
            assert_eq!(receipt.fingerprint, prepared.fingerprint());
            for (key, expected) in [(b"a", b"one"), (b"b", b"two")] {
                assert_eq!(
                    &***snapshot
                        .get(key, &control)
                        .unwrap()
                        .unwrap()
                        .value()
                        .unwrap(),
                    expected
                );
            }
        }
        other => panic!("recovery lost its allocated transaction: {other:?}"),
    }
    let receipt = store.commit(id, &prepared, &control).unwrap();
    assert_eq!(
        store.commit_status(id, &control).unwrap(),
        CommitStatus::Committed(receipt)
    );
}

#[test]
fn unknown_format_is_rejected_without_reinitializing_existing_metadata() {
    let database = Arc::new(
        Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .unwrap(),
    );
    RedbRecordStore::new(Arc::clone(&database)).unwrap();
    let transaction = database.begin_write().unwrap();
    transaction
        .open_table(METADATA)
        .unwrap()
        .insert("format", 99_u64.to_be_bytes().as_slice())
        .unwrap();
    transaction.commit().unwrap();
    assert!(matches!(
        RedbRecordStore::new(Arc::clone(&database)),
        Err(VersionError::InvalidEncoding(_))
    ));
    let transaction = database.begin_read().unwrap();
    assert_eq!(
        read_u64(&transaction.open_table(METADATA).unwrap(), "format").unwrap(),
        99
    );
}

#[test]
fn missing_version_tables_are_not_silently_recreated_on_open() {
    let database = Arc::new(
        Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .unwrap(),
    );
    RedbRecordStore::new(Arc::clone(&database)).unwrap();
    let transaction = database.begin_write().unwrap();
    transaction.delete_table(VERSIONS).unwrap();
    transaction.commit().unwrap();
    assert!(matches!(
        RedbRecordStore::new(Arc::clone(&database)),
        Err(VersionError::InvalidEncoding(_))
    ));
    let transaction = database.begin_read().unwrap();
    assert!(transaction.open_table(VERSIONS).is_err());
}

#[test]
fn an_abort_of_a_known_commit_does_not_attempt_another_physical_commit() {
    let backend = FaultBackend::default();
    let database = Arc::new(
        Database::builder()
            .create_with_backend(backend.clone())
            .unwrap(),
    );
    let store = RedbRecordStore::new(database).unwrap();
    let control = StorageReadControl::with_limit(1024);
    let id = store.allocate_transaction(&control).unwrap();
    let receipt = store
        .commit(
            id,
            &PreparedRecordCommit::new(&[], &control).unwrap(),
            &control,
        )
        .unwrap();
    backend.fail_sync.store(true, Ordering::Relaxed);
    assert_eq!(
        store.abort(id, &control).unwrap(),
        CommitStatus::Committed(receipt)
    );
    assert!(backend.fail_sync.swap(false, Ordering::Relaxed));
}

#[test]
fn exhausted_identifiers_and_commit_sequences_never_wrap_or_publish_records() {
    let database = Arc::new(
        Database::builder()
            .create_with_backend(InMemoryBackend::new())
            .unwrap(),
    );
    let store = RedbRecordStore::new(Arc::clone(&database)).unwrap();
    let control = StorageReadControl::with_limit(1 << 20);
    let id = store.allocate_transaction(&control).unwrap();
    let transaction = database.begin_write().unwrap();
    {
        let mut metadata = transaction.open_table(METADATA).unwrap();
        metadata
            .insert("allocated", u64::MAX.to_be_bytes().as_slice())
            .unwrap();
        metadata
            .insert("sequence", u64::MAX.to_be_bytes().as_slice())
            .unwrap();
    }
    transaction.commit().unwrap();
    assert!(matches!(
        store.allocate_transaction(&control),
        Err(VersionError::TransactionIdsExhausted)
    ));
    let prepared = PreparedRecordCommit::new(
        &[uqa_storage::mvcc::RecordWrite {
            key: b"a",
            expected: None,
            value: Some(b"value"),
        }],
        &control,
    )
    .unwrap();
    assert!(matches!(
        store.commit(id, &prepared, &control),
        Err(CommitFailure::Rejected(VersionError::SequenceExhausted))
    ));
    assert!(store
        .snapshot(&control)
        .unwrap()
        .get(b"a", &control)
        .unwrap()
        .is_none());
    assert_eq!(
        store.commit_status(id, &control).unwrap(),
        CommitStatus::Pending
    );
}
