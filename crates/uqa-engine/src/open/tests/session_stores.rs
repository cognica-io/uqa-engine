//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Independent sessions open each physical store once and retain current row counts.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use uqa_storage::{
    DocumentStore, InvertedIndex, PersistentStorageBackend, PersistentStorageSession,
    StorageBackendResult, StorageSavepointId, VectorIndex, VectorIndexOpenMode, VectorIndexSpec,
};

use super::Engine;
use crate::tests::providers::Provider;

fn pause_statistics(engine: &Engine) {
    engine.release_automatic_statistics_client();
    engine
        .session
        .statistics_worker
        .store(true, Ordering::Release);
}

struct CountedStores {
    inner: Arc<dyn PersistentStorageBackend>,
    documents: AtomicUsize,
    inverted: AtomicUsize,
    vectors: AtomicUsize,
    version_probes: AtomicUsize,
    monitor_available: bool,
}

impl CountedStores {
    fn new(inner: Arc<dyn PersistentStorageBackend>) -> Self {
        Self {
            inner,
            documents: AtomicUsize::new(0),
            inverted: AtomicUsize::new(0),
            vectors: AtomicUsize::new(0),
            version_probes: AtomicUsize::new(0),
            monitor_available: true,
        }
    }
}

impl PersistentStorageBackend for CountedStores {
    fn transaction_model(&self) -> uqa_storage::StorageTransactionModel {
        self.inner.transaction_model()
    }

    fn pin_transaction_snapshot(&self) -> StorageBackendResult<()> {
        self.inner.pin_transaction_snapshot()
    }

    fn transaction_affinity(&self) -> Option<uqa_storage::StorageSessionAffinity> {
        self.inner.transaction_affinity()
    }

    fn supports_concurrent_pinned_read_and_write(&self) -> bool {
        self.inner.supports_concurrent_pinned_read_and_write()
    }

    fn document_store(&self, table: &str) -> Box<dyn DocumentStore> {
        self.documents.fetch_add(1, Ordering::Relaxed);
        self.inner.document_store(table)
    }

    fn inverted_index(
        &self,
        table: &str,
        analyzer: uqa_analysis::Analyzer,
    ) -> Box<dyn InvertedIndex> {
        self.inverted.fetch_add(1, Ordering::Relaxed);
        self.inner.inverted_index(table, analyzer)
    }

    fn vector_index(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: VectorIndexSpec,
        mode: VectorIndexOpenMode,
    ) -> StorageBackendResult<Box<dyn VectorIndex>> {
        self.vectors.fetch_add(1, Ordering::Relaxed);
        self.inner
            .vector_index(table, field, dimensions, spec, mode)
    }

    fn change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.inner.change_version()
    }

    fn catalog_change_version(&self) -> StorageBackendResult<Option<u64>> {
        self.inner.catalog_change_version()
    }

    fn change_version_monitor_is_nonblocking(&self) -> StorageBackendResult<bool> {
        self.version_probes.fetch_add(1, Ordering::Relaxed);
        Ok(self.monitor_available && self.inner.change_version_monitor_is_nonblocking()?)
    }

    fn read_view_revision(
        &self,
    ) -> StorageBackendResult<Option<uqa_storage::key_value::KeyValueReadRevision>> {
        self.inner.read_view_revision()
    }

    fn begin_transaction(&self) -> StorageBackendResult<()> {
        self.inner.begin_transaction()
    }

    fn in_transaction(&self) -> bool {
        self.inner.in_transaction()
    }

    fn transaction_has_written(&self) -> StorageBackendResult<bool> {
        self.inner.transaction_has_written()
    }

    fn commit_transaction(&self) -> StorageBackendResult<()> {
        self.inner.commit_transaction()
    }

    fn rollback_transaction(&self) -> StorageBackendResult<()> {
        self.inner.rollback_transaction()
    }

    fn savepoint(&self, id: StorageSavepointId) -> StorageBackendResult<()> {
        self.inner.savepoint(id)
    }

    fn release_savepoint(&self, id: StorageSavepointId) -> StorageBackendResult<()> {
        self.inner.release_savepoint(id)
    }

    fn rollback_to_savepoint(&self, id: StorageSavepointId) -> StorageBackendResult<()> {
        self.inner.rollback_to_savepoint(id)
    }
}

#[rstest::rstest]
#[case::sqlite(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn reopened_source_shares_its_catalog_until_a_committed_change(#[case] store: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sessions.db");
    let open = || {
        let engine = store.open(&path);
        pause_statistics(&engine);
        engine
    };
    {
        let engine = open();
        // Advance the logical catalog in separate commits. A single batch can
        // happen to have the same number as a fresh physical change monitor.
        engine
            .sql("CREATE TABLE items (id TEXT PRIMARY KEY)", &[])
            .unwrap();
        engine.sql("CREATE TABLE other (id BIGINT)", &[]).unwrap();
        engine.sql("ANALYZE", &[]).unwrap();
    }
    let root = open();
    let backend = root.storage.backend.as_ref().unwrap();
    let restored = root.durable.schemas.snapshot();
    let observed = || {
        Some(
            root.epochs
                .seen_storage_change_version
                .load(Ordering::Acquire),
        )
    };
    assert_eq!(observed(), backend.catalog_change_version().unwrap());
    let sibling = || {
        let session = root.new_session().unwrap();
        pause_statistics(&session);
        assert!(uqa_core::memory::RetainedValue::ptr_eq(
            &root.durable.schemas.snapshot(),
            &session.durable.schemas.snapshot()
        ));
        assert_eq!(observed(), backend.catalog_change_version().unwrap());
        session
    };
    for _ in 0..2 {
        let session = sibling();
        assert!(uqa_core::memory::RetainedValue::ptr_eq(
            &restored,
            &session.durable.schemas.snapshot()
        ));
        assert_eq!(
            session.sql("SELECT 1", &[]).unwrap().value_at(0, 0),
            Some(&uqa_core::Value::Int(1))
        );
    }
    let writer = root.new_session().unwrap();
    pause_statistics(&writer);
    writer.sql("BEGIN; CREATE SCHEMA isolated", &[]).unwrap();
    let schemas = "SELECT nspname FROM pg_namespace WHERE nspname = 'isolated'";
    assert!(sibling().sql(schemas, &[]).unwrap().rows.is_empty());
    writer.sql("ROLLBACK", &[]).unwrap();
    assert!(sibling().sql(schemas, &[]).unwrap().rows.is_empty());
    writer.sql("CREATE SCHEMA isolated", &[]).unwrap();
    assert_eq!(sibling().sql(schemas, &[]).unwrap().rows.len(), 1);
    assert!(!uqa_core::memory::RetainedValue::ptr_eq(
        &restored,
        &root.durable.schemas.snapshot()
    ));
}

#[test]
fn an_exact_view_records_a_generation_once_the_monitor_is_available() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("monitor.db");
    let mut root = Engine::open(&path).unwrap();
    pause_statistics(&root);
    let writer = root.new_session().unwrap();
    pause_statistics(&writer);
    writer.sql("CREATE SCHEMA published", &[]).unwrap();
    let backend = root.storage.backend.take().unwrap();
    let mut pinned = CountedStores::new(Arc::clone(&backend));
    pinned.monitor_available = false;
    root.storage.backend = Some(Arc::new(pinned));
    backend.begin_read_transaction().unwrap();
    root.refresh_pinned_transaction_snapshot().unwrap();
    backend.rollback_transaction().unwrap();
    root.storage.backend = Some(Arc::clone(&backend));
    let current = backend.catalog_change_version().unwrap();
    let observed = || {
        Some(
            root.epochs
                .seen_storage_change_version
                .load(Ordering::Acquire),
        )
    };
    assert_ne!(observed(), current);
    let restored = root.durable.schemas.snapshot();
    root.synchronize_table_catalog().unwrap();
    assert_eq!(observed(), current);
    assert!(uqa_core::memory::RetainedValue::ptr_eq(
        &restored,
        &root.durable.schemas.snapshot()
    ));
}

#[rstest::rstest]
#[case::sqlite(Provider::SQLiteNative)]
#[case::sqlite_kv(Provider::SQLiteKeyValue)]
#[case::redb(Provider::Redb)]
fn shared_sessions_open_each_store_once_and_keep_current_counts(#[case] store: Provider) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session-stores.db");
    let root = store.open(&path);
    let provider = root.storage.provider.as_ref().unwrap();
    pause_statistics(&root);
    root.sql("CREATE TABLE items (id INTEGER PRIMARY KEY, body TEXT, embedding VECTOR(3)); CREATE INDEX items_body ON items USING gin(body) WITH(analyzer='keyword'); CREATE INDEX items_vector ON items USING hnsw(embedding); INSERT INTO items VALUES (1, 'ready now', ARRAY[1.0, 0.0, 0.0]); CREATE TABLE unrelated (id INTEGER)", &[]).unwrap();
    root.synchronize_table_catalog().unwrap();
    root.synchronize_table_data().unwrap();
    root.synchronize_catalog_registries().unwrap();
    for table in root.storage.tables.read().values() {
        table.stored_document_count().unwrap();
        assert!(!table.doc_count_dirty.load(Ordering::Acquire));
    }
    let storage = provider.open_session().unwrap();
    let counted = Arc::new(CountedStores::new(storage.backend));
    let storage = PersistentStorageSession::new(storage.catalog, counted.clone());
    let seeded = root
        .session_from_shared_catalog(&storage, provider)
        .unwrap()
        .expect("unchanged committed catalog must be shared");
    assert_eq!(counted.documents.load(Ordering::Relaxed), 2);
    assert_eq!(counted.inverted.load(Ordering::Relaxed), 2);
    assert_eq!(counted.vectors.load(Ordering::Relaxed), 1);
    for (name, original) in root.storage.tables.read().iter() {
        let tables = seeded.storage.tables.read();
        let copied = &tables[name];
        assert!(!copied.doc_count_dirty.load(Ordering::Acquire));
        assert_eq!(
            copied.doc_count_cache.load(Ordering::Acquire),
            original.doc_count_cache.load(Ordering::Acquire)
        );
        assert!(!Arc::ptr_eq(original, copied));
        assert!(uqa_core::memory::RetainedValue::ptr_eq(
            &original.columns.generation(),
            &copied.columns.generation()
        ));
    }
    let item = seeded.storage.tables.read()
        [&uqa_core::RelationIdentity::from_legacy_name("public.items").unwrap()]
        .clone();
    assert_eq!(item.vector_indexes.read()["embedding"].index_kind(), "hnsw");

    // Public sessions still own their transactions and observe later commits.
    let session = root.new_session().unwrap();
    pause_statistics(&session);
    let count = |engine: &Engine| {
        engine
            .sql("SELECT count(*) FROM items", &[])
            .unwrap()
            .value_at(0, 0)
            .cloned()
            .unwrap()
    };
    assert_eq!(count(&session), uqa_core::Value::Int(1));
    assert!(session
        .sql("SELECT id FROM items WHERE text_match(body, 'ready')", &[])
        .unwrap()
        .rows
        .is_empty());
    let hybrid = "SELECT id FROM items WHERE text_match(body, 'ready now')
                  AND knn_match(embedding, ARRAY[1.0, 0.0, 0.0], 1)";
    assert!(session
        .sql(hybrid, &[])
        .unwrap_err()
        .to_string()
        .contains("expected_relevant"));
    let hits = session
        .sql(
            "SELECT id FROM items WHERE bayesian_match(body, 'ready now', expected_relevant => 0.5)
             AND knn_match(embedding, ARRAY[1.0, 0.0, 0.0], 1)",
            &[],
        )
        .unwrap();
    assert_eq!(hits.rows.len(), 1);
    assert_eq!(hits.value_at(0, 0), Some(&uqa_core::Value::Int(1)));
    root.sql(
        "INSERT INTO items VALUES (2, 'later', ARRAY[0.0, 1.0, 0.0])",
        &[],
    )
    .unwrap();
    assert_eq!(count(&session), uqa_core::Value::Int(2));
    assert_eq!(session.sql(hybrid, &[]).unwrap().rows, hits.rows);
    session
        .sql("BEGIN; DELETE FROM items WHERE id = 1; ROLLBACK", &[])
        .unwrap();
    assert_eq!(count(&session), uqa_core::Value::Int(2));
}

#[test]
fn scalar_mutation_qualifies_rows_without_probing_the_catalog_for_each_identity() {
    let directory = tempfile::tempdir().unwrap();
    let mut engine = crate::tests::native_storage::legacy_engine(&directory.path().join("rows.db"));
    pause_statistics(&engine);
    engine
        .sql(
            "CREATE TABLE few (id INTEGER PRIMARY KEY); CREATE TABLE many (id INTEGER PRIMARY KEY); \
             INSERT INTO few SELECT g FROM generate_series(1, 8) AS g; \
             INSERT INTO many SELECT g FROM generate_series(1, 256) AS g",
            &[],
        )
        .unwrap();
    engine
        .sql("BEGIN ISOLATION LEVEL REPEATABLE READ", &[])
        .unwrap();
    assert_eq!(
        engine
            .sql("SELECT count(*) FROM many", &[])
            .unwrap()
            .value_at(0, 0),
        Some(&uqa_core::Value::Int(256))
    );
    let counted = Arc::new(CountedStores::new(engine.storage.backend.take().unwrap()));
    engine.storage.backend = Some(counted.clone());
    let qualify = |table| {
        counted.version_probes.store(0, Ordering::Relaxed);
        let result = engine
            .sql(&format!("DELETE FROM {table} WHERE id % 1000 = 999"), &[])
            .unwrap();
        assert_eq!(result.affected_rows, 0);
        counted.version_probes.load(Ordering::Relaxed)
    };
    let few = qualify("few");
    let many = qualify("many");
    assert!(few > 0, "the statement must check its fixed catalog view");
    assert!(
        many <= few,
        "catalog probes for 8 and 256 rows: {few}, {many}"
    );
    engine.sql("ROLLBACK", &[]).unwrap();
}
