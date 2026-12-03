//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::providers::{compare_full_and_incremental_restores, destination};
use super::{capture, prepare, repository, Engine, RestoreOptions, StorageReadControl, Value};
use crate::tests::providers::Provider;
use std::collections::BTreeMap;
use uqa_core::DocId;
use uqa_storage::{document_store::Document, DocumentMetadata, StoredDocument, TupleLocation};

fn document(value: i64) -> Document {
    Document::from([("value".into(), Value::Int(value))])
}

fn greatest_id(provider: Provider) -> DocId {
    match provider {
        Provider::SQLiteNative => i64::MAX as u64,
        Provider::Memory | Provider::SQLiteKeyValue | Provider::Redb => u64::MAX,
    }
}

fn metadata(db: &Engine, id: DocId) -> Option<DocumentMetadata> {
    db.get_query_document_metadata("located", id).unwrap()
}

fn location(db: &Engine, id: DocId) -> TupleLocation {
    metadata(db, id).unwrap().tuple_location().unwrap()
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn online_backups_restore_committed_versions_while_the_source_holds_row_marks(
    #[case] provider: Provider,
) {
    let directory = tempfile::tempdir().unwrap();
    let source = provider.open(&directory.path().join("source"));
    let repo = repository(&directory.path().join("archive"));
    source
        .sql(
            "CREATE TABLE located(value int); INSERT INTO located VALUES (1),(2),(3)",
            &[],
        )
        .unwrap();
    let parent = capture(&source, &repo, None);
    source.sql("DELETE FROM located WHERE value=1; UPDATE located SET value=4 WHERE value=2; INSERT INTO located VALUES (5)", &[]).unwrap();
    source
        .sql(
            "BEGIN; SAVEPOINT child; SELECT value FROM located FOR UPDATE",
            &[],
        )
        .unwrap();
    let ids = "SELECT transactionid FROM pg_locks WHERE locktype='transactionid' AND granted ORDER BY transactionid::text::bigint";
    let held = source.sql(ids, &[]).unwrap().rows;
    assert_eq!(held.len(), 2);
    let incremental = capture(&source, &repo, Some(parent.backup()));
    let full = capture(&source, &repo, None);
    let control = StorageReadControl::with_limit(32 << 20);
    for (name, root) in [("incremental", incremental), ("full", full)] {
        let authority = Engine::new();
        let mut job = authority
            .begin_restore(
                &repo,
                root.backup(),
                destination(provider, &directory.path().join(name)),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert!(restored.sql(ids, &[]).unwrap().rows.is_empty());
        let rows = restored
            .sql(
                "SELECT value FROM located ORDER BY value FOR UPDATE NOWAIT",
                &[],
            )
            .unwrap()
            .rows;
        assert_eq!(
            rows.iter().map(|row| &row["value"]).collect::<Vec<_>>(),
            [&Value::Int(3), &Value::Int(4), &Value::Int(5)]
        );
    }
    assert_eq!(source.sql(ids, &[]).unwrap().rows, held);
    source.sql("ROLLBACK", &[]).unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn stored_tuple_versions_survive_full_and_incremental_restore(#[case] provider: Provider) {
    let maximum = greatest_id(provider);
    let ids = [0, 7, maximum - 1, maximum];
    let (original, changed) = compare_full_and_incremental_restores(
        provider,
        |db| {
            db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
            for (id, value) in [(maximum, 1), (0, 2), (7, 3)] {
                db.add_document("located", id, document(value)).unwrap();
            }
            assert_eq!(location(db, maximum), TupleLocation::new(0, 1).unwrap());
            assert_ne!(location(db, 0), location(db, 7));
        },
        |db| {
            let original = location(db, 7);
            db.sql("BEGIN; SAVEPOINT before_change", &[]).unwrap();
            assert!(db
                .update_document_fields("located", 7, document(4), BTreeMap::new())
                .unwrap());
            assert_ne!(location(db, 7), original);
            db.sql("ROLLBACK TO before_change; COMMIT", &[]).unwrap();
            assert_eq!(location(db, 7), original);
            db.sql(
                "BEGIN; SELECT value FROM located WHERE value = 3 FOR UPDATE; COMMIT",
                &[],
            )
            .unwrap();
            assert_eq!(location(db, 7), original);
            db.delete_document("located", 0).unwrap();
            db.update_document_fields("located", 7, document(5), BTreeMap::new())
                .unwrap();
            db.add_document("located", maximum - 1, document(6))
                .unwrap();
        },
        |db| ids.map(|id| metadata(db, id)),
    );
    assert!(changed[0].is_none());
    assert_ne!(
        original[1].unwrap().tuple_location(),
        changed[1].unwrap().tuple_location()
    );
    assert!(original[2].is_none());
    assert!(changed[2].unwrap().tuple_location().is_some());
    assert_eq!(original[3], changed[3]);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn sql_rewrites_and_storage_replacement_use_the_owning_generation(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("source"));
    db.sql(
        "CREATE TABLE located(id integer PRIMARY KEY, value integer)",
        &[],
    )
    .unwrap();
    db.sql("BEGIN; INSERT INTO located VALUES (1, 10)", &[])
        .unwrap();
    let aborted = location(&db, 1);
    db.sql("ROLLBACK; INSERT INTO located VALUES (1, 20)", &[])
        .unwrap();
    let inserted = location(&db, 1);
    assert_ne!(aborted, inserted);
    db.sql(
        "BEGIN; SELECT * FROM located FOR NO KEY UPDATE; SELECT * FROM located FOR UPDATE",
        &[],
    )
    .unwrap();
    assert_eq!(location(&db, 1), inserted);
    db.sql("UPDATE located SET value = 30 WHERE id = 1", &[])
        .unwrap();
    let updated = location(&db, 1);
    assert_ne!(updated, inserted);
    db.sql(
        "COMMIT; BEGIN; TRUNCATE located; INSERT INTO located VALUES (1, 40)",
        &[],
    )
    .unwrap();
    let first = TupleLocation::new(0, 1).unwrap();
    assert_eq!(location(&db, 1), first);
    db.sql("ROLLBACK", &[]).unwrap();
    assert_eq!(location(&db, 1), updated);
    db.sql("TRUNCATE located; INSERT INTO located VALUES (1, 50)", &[])
        .unwrap();
    assert_eq!(location(&db, 1), first);
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn empty_table_restores_its_tuple_allocation_floor(#[case] provider: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let db = provider.open(&directory.path().join("source"));
    let repo = repository(&directory.path().join("archive"));
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    db.add_document("located", 0, document(1)).unwrap();
    let deleted = location(&db, 0);
    let parent = capture(&db, &repo, None);
    db.delete_document("located", 0).unwrap();
    let incremental = capture(&db, &repo, Some(parent.backup()));
    let full = capture(&db, &repo, None);
    let control = StorageReadControl::with_limit(32 << 20);
    let authority = Engine::new();
    let next = [("incremental", incremental), ("full", full)].map(|(name, root)| {
        let path = directory.path().join(name);
        let mut job = authority
            .begin_restore(
                &repo,
                root.backup(),
                destination(provider, &path),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut job);
        let restored = job.publish().unwrap();
        assert!(metadata(&restored, 0).is_none());
        restored.add_document("located", 0, document(2)).unwrap();
        location(&restored, 0)
    });
    assert!(next[0] > deleted);
    assert_eq!(next[0], next[1]);
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn independent_sessions_reserve_different_tuple_blocks_and_reopen(#[case] provider: Provider) {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("source");
    let db = provider.open(&path);
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    let peer = db.new_session().unwrap();
    db.add_document("located", 7, document(1)).unwrap();
    peer.add_document("located", 8, document(2)).unwrap();
    let first = location(&db, 7);
    let second = location(&peer, 8);
    assert_ne!(first.block(), second.block());
    drop((db, peer));
    let reopened = provider.open(&path);
    assert_eq!(location(&reopened, 7), first);
    assert_eq!(location(&reopened, 8), second);
    reopened.delete_document("located", 8).unwrap();
    reopened.add_document("located", 8, document(3)).unwrap();
    assert_ne!(location(&reopened, 8), second);
}

#[test]
fn serialized_provider_reopens_the_tuple_floor_after_deletion() {
    use std::sync::Arc;
    use uqa_storage_sqlite::{Catalog, ManagedConnection, SQLiteStorageBackend};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("serialized");
    let open = || {
        let connection = ManagedConnection::open(&path).unwrap();
        let catalog = Catalog::open(connection.clone()).unwrap();
        Engine::from_persistent_backends(
            Arc::new(catalog),
            Arc::new(SQLiteStorageBackend::new(connection)),
        )
        .unwrap()
    };
    let db = open();
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    assert!(db
        .storage
        .backend
        .as_ref()
        .unwrap()
        .identifier_allocator()
        .is_none());
    db.add_document("located", 9, document(3)).unwrap();
    let first = location(&db, 9);
    db.delete_document("located", 9).unwrap();
    drop(db);
    let reopened = open();
    reopened.add_document("located", 18, document(6)).unwrap();
    assert!(location(&reopened, 18) > first);
    reopened.sql("TRUNCATE located", &[]).unwrap();
    reopened.add_document("located", 9, document(7)).unwrap();
    assert_eq!(location(&reopened, 9), first);
}

fn previous_rows(db: &Engine, remove: Option<DocId>, rows: &[(DocId, i64)]) {
    db.sql("BEGIN", &[]).unwrap();
    db.prepare_explicit_transaction_writer().unwrap();
    if let Some(catalog) = &db.storage.catalog {
        catalog
            .delete_metadata("uqa.storage.tuple_locations")
            .unwrap();
    }
    let table = db.require_table("located").unwrap();
    {
        let mut store = table.document_store.write();
        if let Some(id) = remove {
            store.delete(id).unwrap();
        }
        for &(id, value) in rows {
            let row = StoredDocument::with_metadata(
                document(value),
                DocumentMetadata::with_tuple_xmin(42),
            );
            store.put_stored(id, row).unwrap();
        }
    }
    db.sql("COMMIT", &[]).unwrap();
}

#[rstest::rstest]
#[case::memory(Provider::Memory)]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn predecessor_tuple_rows_restore_from_full_and_incremental_images(#[case] provider: Provider) {
    let temporary = tempfile::tempdir().unwrap();
    let repo = repository(&temporary.path().join("repository"));
    let db = provider.open(&temporary.path().join("legacy"));
    let maximum = greatest_id(provider);
    db.sql("CREATE TABLE located(value integer)", &[]).unwrap();
    previous_rows(&db, None, &[(maximum, 11), (0, 12), (42, 13)]);
    assert_eq!(metadata(&db, maximum).unwrap().tuple_location(), None);
    let parent = capture(&db, &repo, None);
    let unchanged = capture(&db, &repo, Some(parent.backup()));
    previous_rows(&db, Some(42), &[(maximum, 14), (7, 15)]);
    let child = capture(&db, &repo, Some(unchanged.backup()));
    let full = capture(&db, &repo, None);
    drop(db);
    let control = StorageReadControl::with_limit(32 << 20);
    for (name, root, middle, high_value) in [
        ("parent", parent, 42, 11),
        ("unchanged", unchanged, 42, 11),
        ("changed", child, 7, 14),
        ("full", full, 7, 14),
    ] {
        let path = temporary.path().join(name);
        let mut restore = Engine::new()
            .begin_restore(
                &repo,
                root.backup(),
                destination(provider, &path),
                RestoreOptions::new(32 << 20, 8 << 20),
                &control,
            )
            .unwrap();
        prepare(&mut restore);
        let db = restore.publish().unwrap();
        db.sql("BEGIN READ ONLY", &[]).unwrap();
        for (offset, id) in [(1, 0), (2, middle), (3, maximum)] {
            let stored = metadata(&db, id).unwrap();
            assert_eq!(stored.tuple_xmin(), Some(42), "{name}");
            assert_eq!(
                stored.tuple_location(),
                TupleLocation::new(0, offset),
                "{name}, id {id}"
            );
        }
        let table = db.require_table("located").unwrap();
        assert_eq!(
            table.document_store.read().get(maximum).unwrap().unwrap(),
            document(high_value)
        );
        db.sql("COMMIT", &[]).unwrap();
        db.add_document("located", 9, document(16)).unwrap();
        assert!(
            ![0, middle, maximum]
                .iter()
                .any(|&id| location(&db, id) == location(&db, 9)),
            "{name}"
        );
    }
}

#[rstest::rstest]
#[case::sqlite_native(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn unknown_tuple_storage_format_rejects_the_private_backup_candidate(
    #[case] provider: Provider,
    #[values("uqa.storage.tuple_locations", "uqa.catalog.relation_tuple_locations")] format: &str,
) {
    let root = tempfile::tempdir().unwrap();
    let repo = repository(&root.path().join("archive"));
    let db = provider.open(&root.path().join("source"));
    db.sql("BEGIN", &[]).unwrap();
    db.prepare_explicit_transaction_writer().unwrap();
    db.storage
        .catalog
        .as_ref()
        .unwrap()
        .set_metadata(format, "2")
        .unwrap();
    db.sql("COMMIT", &[]).unwrap();
    let saved = capture(&db, &repo, None);
    let control = StorageReadControl::with_limit(32 << 20);
    let dest = root.path().join("destination");
    let authority = Engine::new();
    let job = authority
        .begin_restore(
            &repo,
            saved.backup(),
            destination(provider, &dest),
            RestoreOptions::new(32 << 20, 8 << 20),
            &control,
        )
        .unwrap();
    super::assert_unusable(job, "unsupported tuple location format");
    assert!(!dest.join("database").exists());
}
