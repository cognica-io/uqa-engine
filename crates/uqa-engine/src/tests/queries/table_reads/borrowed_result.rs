//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The public statement adapter reaches native collection through its retained table owner.

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use uqa_core::{DocId, Value};
use uqa_storage::{DocumentStore, SharedDocumentRow, StorageBackendResult, StoredDocument};

#[derive(Debug, Default)]
struct Counts {
    lengths: AtomicUsize,
    identities: AtomicUsize,
    headers: AtomicUsize,
    documents: AtomicUsize,
    shared: AtomicUsize,
    borrowed: AtomicUsize,
    projected: AtomicUsize,
    page_reads: AtomicUsize,
}

struct Observed<T> {
    inner: T,
    counts: Arc<Counts>,
}

impl<T: std::ops::Deref<Target = dyn DocumentStore> + Send + Sync> DocumentStore for Observed<T> {
    fn put_stored(&mut self, _: DocId, _: StoredDocument) -> StorageBackendResult<()> {
        panic!("read-only query")
    }
    fn delete(&mut self, _: DocId) -> StorageBackendResult<()> {
        panic!("read-only query")
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        panic!("read-only query")
    }
    fn get_stored(&self, id: DocId) -> StorageBackendResult<Option<StoredDocument>> {
        self.counts.documents.fetch_add(1, Ordering::Relaxed);
        self.inner.get_stored(id)
    }
    fn get_metadata(
        &self,
        id: DocId,
    ) -> StorageBackendResult<Option<uqa_storage::DocumentMetadata>> {
        self.counts.headers.fetch_add(1, Ordering::Relaxed);
        self.inner.get_metadata(id)
    }
    fn ids_follow_tuple_order(&self) -> bool {
        self.inner.ids_follow_tuple_order()
    }

    fn next_doc_ids_controlled(
        &self,
        after: Option<DocId>,
        limit: usize,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<uqa_core::memory::BudgetedVec<DocId>> {
        self.counts.identities.fetch_add(1, Ordering::Relaxed);
        self.inner.next_doc_ids_controlled(after, limit, control)
    }

    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        self.counts.identities.fetch_add(1, Ordering::Relaxed);
        self.inner.doc_ids()
    }
    fn len(&self) -> StorageBackendResult<usize> {
        self.counts.lengths.fetch_add(1, Ordering::Relaxed);
        self.inner.len()
    }
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        Ok(Arc::new(Observed {
            inner: self.inner.snapshot()?,
            counts: Arc::clone(&self.counts),
        }))
    }
    fn writable_snapshot(&self) -> StorageBackendResult<Box<dyn DocumentStore>> {
        Ok(Box::new(Observed {
            inner: self.inner.writable_snapshot()?,
            counts: Arc::clone(&self.counts),
        }))
    }

    fn next_shared_fields(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
    ) -> StorageBackendResult<Option<Vec<(DocId, SharedDocumentRow)>>> {
        let rows = self.inner.next_shared_fields(after, limit, fields)?;
        self.counts
            .shared
            .fetch_add(rows.as_ref().map_or(0, Vec::len), Ordering::Relaxed);
        Ok(rows)
    }
    fn visit_next_shared_rows(
        &self,
        after: Option<DocId>,
        limit: usize,
        prefetch: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, uqa_storage::document_store::SharedRowInput<'_>) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        let count = self
            .inner
            .visit_next_shared_rows(after, limit, prefetch, fields, visitor)?;
        if let Some(visited) = count {
            self.counts.page_reads.fetch_add(1, Ordering::Relaxed);
            self.counts.projected.fetch_add(visited, Ordering::Relaxed);
        }
        Ok(count)
    }

    fn for_each_next_shared_fields_borrowed(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> Option<usize> {
        let visited = self
            .inner
            .for_each_next_shared_fields_borrowed(after, limit, fields, visitor)?;
        self.counts.borrowed.fetch_add(visited, Ordering::Relaxed);
        Some(visited)
    }
}

fn observe(engine: &crate::Engine, name: &str) -> Arc<Counts> {
    let counts = Arc::new(Counts::default());
    {
        let table = engine.require_table(name).unwrap();
        let mut documents = table.document_store.write();
        let inner = std::mem::replace(
            &mut *documents,
            uqa_storage::StorageHandle::new(Box::new(uqa_storage::MemoryDocumentStore::new())),
        );
        *documents = uqa_storage::StorageHandle::new(Box::new(Observed {
            inner,
            counts: Arc::clone(&counts),
        }));
    }
    counts
}

#[test]
fn public_cursor_filters_before_retaining_rows_and_resumes_at_the_next_id() {
    let engine = crate::Engine::new();
    let rows = uqa_execution::DEFAULT_BATCH_SIZE * 2 + 3;
    engine
        .sql(
            &format!(
                "CREATE TABLE readings (id BIGINT PRIMARY KEY, quantity BIGINT);
                  INSERT INTO readings SELECT n, n FROM generate_series(1, {rows}) AS g(n)"
            ),
            &[],
        )
        .unwrap();
    let counts = observe(&engine, "readings");
    let sql = format!(
        "SELECT id AS n, quantity AS n FROM readings WHERE quantity > {} ORDER BY id",
        rows - 2
    );
    let cursor = engine.sql_cursor(&sql, &[]).unwrap();
    assert_eq!(cursor.columns(), ["n", "n"]);
    assert_eq!(cursor.row_count(), 2);
    let mut ids = Vec::new();
    for batch in cursor {
        let batch = batch.unwrap();
        let columns = batch.columns();
        assert_eq!(columns[0].values, columns[1].values);
        ids.extend_from_slice(&columns[0].values);
    }
    let last = i64::try_from(rows).unwrap();
    assert_eq!(ids, [Value::Int(last - 1), Value::Int(last)]);
    assert_eq!(counts.projected.load(Ordering::Relaxed), rows);
    assert_eq!(counts.shared.load(Ordering::Relaxed), 0);
    assert!(
        counts.page_reads.load(Ordering::Relaxed)
            <= rows.div_ceil(uqa_execution::DEFAULT_BATCH_SIZE) + 1,
        "{counts:?}"
    );
}

#[test]
fn public_sql_counts_visible_rows_without_identity_or_field_reads() {
    let engine = crate::Engine::new();
    engine.sql(
        "CREATE TABLE details (id text, kind text, body text, PRIMARY KEY (id, kind));
         INSERT INTO details VALUES ('item','x',repeat('x', 3072)), ('item','y', NULL), ('item','z','kept');
         UPDATE details SET body = repeat('x', 24576) WHERE kind = 'x'",
        &[],
    ).unwrap();
    let counts = observe(&engine, "details");
    let cold = engine
        .require_table("details")
        .unwrap()
        .doc_count_dirty
        .load(Ordering::Acquire);
    for query in [
        "SELECT count(*) AS n FROM details",
        "SELECT pg_catalog.count(*) AS n FROM details",
    ] {
        let result = engine.sql(query, &[]).unwrap();
        assert_eq!(result.rows[0]["n"], Value::Int(3));
    }
    let result = engine
        .sql(
            "EXPLAIN (ANALYZE, FORMAT JSON) SELECT count(*) FROM details",
            &[],
        )
        .unwrap();
    let Some(Value::Json(payload)) = result.value_at(0, 0) else {
        panic!("JSON plan")
    };
    let json: serde_json::Value = serde_json::from_str(payload).unwrap();
    let plans = json[0]["Node Executions"].as_array().unwrap();
    assert!(
        plans
            .iter()
            .any(|p| p["Node Type"] == "Relation Scan" && p["Actual Rows"] == 3),
        "{json}"
    );
    assert_eq!(
        counts.lengths.load(Ordering::Relaxed),
        usize::from(cold),
        "{counts:?}"
    );
    assert_eq!(counts.identities.load(Ordering::Relaxed), 0);
    assert_eq!(counts.headers.load(Ordering::Relaxed), 0);
    assert_eq!(counts.documents.load(Ordering::Relaxed), 0);
    assert_eq!(counts.borrowed.load(Ordering::Relaxed), 0);
    assert_eq!(counts.shared.load(Ordering::Relaxed), 0);
    let result = engine
        .sql("SELECT count(body) AS n FROM details", &[])
        .unwrap();
    assert_eq!(result.rows[0]["n"], Value::Int(2));
}

#[test]
fn public_sql_collects_stored_values_without_per_row_shared_ownership() {
    let engine = crate::Engine::new();
    engine
        .sql("CREATE TABLE native_results (id BIGINT PRIMARY KEY, body TEXT, quantity BIGINT, extended_price BIGINT)", &[])
        .unwrap();
    engine.sql("INSERT INTO native_results SELECT n, CASE WHEN n % 3 = 0 THEN NULL ELSE '日本λ-' || n::text END, n % 50, n * 10 FROM generate_series(1, 128) AS g(n)", &[]).unwrap();
    let counts = observe(&engine, "native_results");
    let result = engine
        .sql("SELECT body AS same, id AS same FROM native_results", &[])
        .unwrap();
    assert_eq!(result.columns, ["same", "same"]);
    assert_eq!(
        result.column_types,
        [
            Some(uqa_sql::ColumnType::Text),
            Some(uqa_sql::ColumnType::BigInteger)
        ]
    );
    assert_eq!(result.rows.len(), 128);
    for position in 0..128 {
        let id = i64::try_from(position + 1).unwrap();
        let body = if id % 3 == 0 {
            Value::Null
        } else {
            Value::Str(format!("日本λ-{id}"))
        };
        assert_eq!(result.value_at(position, 0), Some(&body));
        assert_eq!(result.value_at(position, 1), Some(&Value::Int(id)));
        assert_eq!(result.rows[position]["same"], body);
        assert_eq!(result.rows[position]["same_1"], Value::Int(id));
    }
    assert_eq!(counts.borrowed.load(Ordering::Relaxed), 128);
    assert_eq!(counts.shared.load(Ordering::Relaxed), 0);

    counts.borrowed.store(0, Ordering::Relaxed);
    let result = engine
        .sql(
            "SELECT id, extended_price FROM native_results WHERE quantity < 40 ORDER BY id",
            &[],
        )
        .unwrap();
    let expected = (1_i64..=128).filter(|id| id % 50 < 40).collect::<Vec<_>>();
    assert_eq!(result.rows.len(), expected.len());
    for (position, id) in expected.into_iter().enumerate() {
        assert_eq!(result.value_at(position, 0), Some(&Value::Int(id)));
        assert_eq!(result.value_at(position, 1), Some(&Value::Int(id * 10)));
    }
    assert_eq!(counts.borrowed.load(Ordering::Relaxed), 128);
    assert_eq!(counts.shared.load(Ordering::Relaxed), 0);
}
