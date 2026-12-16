//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A writer exits with an unresolved receipt after a successful physical
//! commit. The next process must recover the original catalog and changes.
use super::*;
use std::process::Command;
use uqa_storage::{
    key_value::conformance::CommitFaults,
    mvcc::{
        CommitStatus, DatabaseId, StorageTransactionId, VersionedKeyValueStore,
        VersionedPersistence, VersionedSessionOptions,
    },
    KeyValueCatalog, KeyValueStorageBackend, KeyValueStore,
};
use uqa_storage_sqlite::SQLiteRecordStore;

const HANDOFF: &str = "transaction.json";

fn persistence(path: &Path, redb: bool) -> Arc<dyn VersionedPersistence> {
    if redb {
        Arc::new(RedbStorage::open(path).unwrap().record_store().unwrap())
    } else {
        Arc::new(SQLiteRecordStore::new(&ManagedConnection::open(path).unwrap()).unwrap())
    }
}

fn open(backend: Arc<dyn VersionedPersistence>) -> Engine {
    let store: Arc<dyn KeyValueStore> = Arc::new(VersionedKeyValueStore::new(
        backend,
        None,
        VersionedSessionOptions::default(),
    ));
    startup()
        .unwrap()
        .from_persistent_backends(
            Arc::new(KeyValueCatalog::new(store.clone())),
            Arc::new(KeyValueStorageBackend::new(store)),
        )
        .unwrap()
}

fn publish(directory: &Path, redb: bool) -> ! {
    let faults = Arc::new(CommitFaults::new(persistence(
        &directory.join("telemetry"),
        redb,
    )));
    let db = open(faults.clone());
    run(&db).unwrap();
    rows(&db, "BEGIN");
    rows(&db, UPGRADE);
    rows(&db, GRADED);
    rows(&db, ANALYZE);
    faults.lose_next_commit_reply();
    let error = db.commit().unwrap_err();
    assert_eq!(error.sqlstate(), Some("08007"), "{error:?}");
    let id = db.pending_commit().unwrap();
    fails(&db, ALL, "08007");
    assert_eq!(db.pending_commit(), Some(id));
    let handoff = serde_json::to_vec(&(id.database().as_bytes(), id.allocation())).unwrap();
    std::fs::write(directory.join(HANDOFF), handoff).unwrap();
    // Leave the database without giving the session a chance to acknowledge.
    std::process::exit(0)
}

#[test]
fn lost_upgrade_response_resolves_from_the_original_receipt_after_process_exit() {
    const CHILD: &str = "UQA_TEST_SERIES_COMMIT_DIRECTORY";
    if let Some(directory) = std::env::var_os(CHILD) {
        let dir = Path::new(&directory);
        let redb: bool =
            serde_json::from_slice(&std::fs::read(dir.join("provider.json")).unwrap()).unwrap();
        publish(dir, redb)
    }
    for redb in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path();
        std::fs::write(
            directory.join("provider.json"),
            serde_json::to_vec(&redb).unwrap(),
        )
        .unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .arg("lost_upgrade_response_resolves_from_the_original_receipt_after_process_exit")
            .arg("--nocapture")
            .env(CHILD, directory)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let (database, allocation): ([u8; 16], u64) =
            serde_json::from_slice(&std::fs::read(directory.join(HANDOFF)).unwrap()).unwrap();
        let id = StorageTransactionId::new(DatabaseId::from_bytes(database), allocation).unwrap();
        let records = persistence(&directory.join("telemetry"), redb);
        let status = records
            .commit_status(id, &StorageReadControl::with_limit(1 << 20))
            .unwrap();
        let CommitStatus::Committed(receipt) = status else {
            panic!("{status:?}")
        };
        assert_eq!(receipt.transaction, id);
        let reopened = open(records);
        let (data, statistics) = observed(&reopened);
        assert_eq!(statistics.len(), 4);
        assert_eq!(data.len(), 3);
        assert_eq!(data[1]["quality"], Value::Int(8));
        assert_eq!(reopened.pending_commit(), None);
    }
}
