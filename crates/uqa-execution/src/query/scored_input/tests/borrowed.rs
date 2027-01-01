//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::query::scored_input::{ScoredDocumentSource, ScoredInput};
use crate::query::table_read::TableRead;
use crate::{RowSource, ScalarExpr};
use parking_lot::{RwLock, RwLockReadGuard};
use std::sync::Arc;
use uqa_core::{DocId, Value};
use uqa_sql::ast::{BinaryOp, ColumnDef};
use uqa_storage::{DocumentStore, MemoryDocumentStore, StorageBackendResult, StoredDocument};

enum CursorMode {
    Shared,
    Borrowed,
    FailOnStop,
    CountPages(Arc<std::sync::atomic::AtomicUsize>),
}

struct CursorDocuments(MemoryDocumentStore, CursorMode);

impl DocumentStore for CursorDocuments {
    fn ids_follow_tuple_order(&self) -> bool {
        self.0.ids_follow_tuple_order()
    }

    fn put_stored(&mut self, _: DocId, _: StoredDocument) -> StorageBackendResult<()> {
        unreachable!()
    }
    fn get_stored(&self, _: DocId) -> StorageBackendResult<Option<StoredDocument>> {
        panic!("scan must not point-read rows")
    }
    fn delete(&mut self, _: DocId) -> StorageBackendResult<()> {
        unreachable!()
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        unreachable!()
    }
    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        panic!("scan must not split identity and value reads")
    }
    fn len(&self) -> StorageBackendResult<usize> {
        self.0.len()
    }
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        unreachable!()
    }
    fn for_each_fields_multi_ref_with_presence(
        &self,
        ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        assert!(
            matches!(self.1, CursorMode::Shared),
            "pure point consumers must use the borrowed projection"
        );
        self.0
            .for_each_fields_multi_ref_with_presence(ids, fields, visitor)
    }
    fn for_each_fields_multi_borrowed(
        &self,
        ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        assert!(
            !matches!(self.1, CursorMode::Shared),
            "an unrestricted aggregate must not borrow storage"
        );
        let mut stopped = false;
        let result =
            self.0
                .for_each_fields_multi_borrowed(ids, fields, &mut |id, present, values| {
                    let more = visitor(id, present, values);
                    stopped = !more;
                    more
                })?;
        if stopped && matches!(self.1, CursorMode::FailOnStop) {
            return Err(uqa_storage::StorageBackendError::Other(
                "post-visitor failure".into(),
            ));
        }
        Ok(result)
    }
    fn for_each_next_fields_borrowed(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        assert!(
            !matches!(self.1, CursorMode::Shared),
            "stable shared rows must not be copied through the borrowed cursor"
        );
        let limit = if let CursorMode::CountPages(ref calls) = self.1 {
            calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            limit
        } else {
            limit.min(1)
        };
        let mut stopped = false;
        let result = self
            .0
            .for_each_next_fields(after, limit, fields, &mut |id, values| {
                let more = visitor(id, values);
                stopped = !more;
                more
            })?;
        if stopped && matches!(self.1, CursorMode::FailOnStop) {
            return Err(uqa_storage::StorageBackendError::Other(
                "post-visitor failure".into(),
            ));
        }
        Ok(result)
    }
    fn next_shared_fields(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
    ) -> StorageBackendResult<Option<Vec<(DocId, uqa_storage::document_store::SharedDocumentRow)>>>
    {
        if matches!(self.1, CursorMode::Shared) {
            self.0.next_shared_fields(after, limit.min(1), fields)
        } else {
            Ok(None)
        }
    }
}

struct Table(RwLock<uqa_storage::StorageHandle<dyn DocumentStore>>);

impl TableRead for Table {
    fn column_definitions(&self) -> Vec<ColumnDef> {
        Vec::new()
    }
    fn read_documents(&self) -> RwLockReadGuard<'_, uqa_storage::StorageHandle<dyn DocumentStore>> {
        self.0.read()
    }

    fn maps_integer_keys(&self) -> bool {
        true
    }
}

fn table() -> Arc<dyn TableRead> {
    table_with_shared(false)
}

fn table_with_shared(shared: bool) -> Arc<dyn TableRead> {
    table_with_cursor(if shared {
        CursorMode::Shared
    } else {
        CursorMode::Borrowed
    })
}

fn table_with_cursor(mode: CursorMode) -> Arc<dyn TableRead> {
    table_with_rows(|documents| Box::new(CursorDocuments(documents, mode)))
}

fn table_with_rows(
    provider: impl FnOnce(MemoryDocumentStore) -> Box<dyn DocumentStore>,
) -> Arc<dyn TableRead> {
    let mut documents = MemoryDocumentStore::new();
    for id in [1, 3, 5, 7, 9] {
        documents
            .put(id, [("key".into(), Value::Int(id as i64))].into())
            .unwrap();
    }
    Arc::new(Table(RwLock::new(uqa_storage::StorageHandle::new(
        provider(documents),
    ))))
}

fn predicate() -> crate::ProjectedPredicate {
    crate::ProjectedPredicate::compile_with_schema(
        &ScalarExpr::Binary {
            op: BinaryOp::Greater,
            lhs: Box::new(ScalarExpr::Column("key".into())),
            rhs: Box::new(ScalarExpr::Literal(Value::Int(5))),
        },
        &crate::RowSchema::new(vec!["key".into(), "missing".into()]),
        &[],
    )
    .unwrap()
    .unwrap()
}

#[test]
fn borrowed_scored_scan_advances_rejected_pages_and_preserves_metadata() {
    let mut source = ScoredDocumentSource::new(
        "t",
        table(),
        ScoredInput::All,
        vec!["key".into(), "missing".into(), "_doc_id".into()],
        None,
        Some(predicate()),
    );
    assert_eq!(source.next_physical_batch(0).unwrap().len(), 0);
    let rows = source.next_physical_batch(2).unwrap();
    assert_eq!(rows.len(), 2);
    for (row, id) in rows.iter().zip([7, 9]) {
        assert_eq!(row.value(0), Some(&Value::Int(id)));
        assert_eq!(row.value(1), Some(&Value::Null));
        assert_eq!(row.value(2), Some(&Value::Int(id)));
    }
    assert_eq!(source.next_physical_batch(2).unwrap().len(), 0);
}

#[test]
fn filtered_demand_stops_at_the_first_match_and_resumes_after_it() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let mut source = ScoredDocumentSource::new(
        "t",
        table_with_cursor(CursorMode::CountPages(Arc::clone(&calls))),
        ScoredInput::All,
        vec!["key".into()],
        None,
        Some(predicate()),
    );
    for (page, key) in [(1, 7), (2, 9)] {
        let rows = source.next_physical_batch(1).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].value(0), Some(&Value::Int(key)));
        assert_eq!(calls.load(Ordering::Relaxed), page);
    }
    assert!(source.next_physical_batch(1).unwrap().is_empty());
}

#[test]
fn a_provider_failure_after_satisfying_demand_still_reaches_the_consumer() {
    let mut source = ScoredDocumentSource::new(
        "t",
        table_with_cursor(CursorMode::FailOnStop),
        ScoredInput::All,
        vec!["key".into()],
        None,
        Some(predicate()),
    );
    let error = source.next_physical_batch(1).unwrap_err();
    assert!(
        error.to_string().contains("post-visitor failure"),
        "{error}"
    );
}

#[test]
fn a_filtered_cursor_observes_cancellation_before_acquiring_another_page() {
    struct CancelOnRead(Arc<dyn TableRead>, uqa_core::CancellationToken);

    impl TableRead for CancelOnRead {
        fn column_definitions(&self) -> Vec<ColumnDef> {
            self.0.column_definitions()
        }

        fn read_documents(
            &self,
        ) -> RwLockReadGuard<'_, uqa_storage::StorageHandle<dyn DocumentStore>> {
            let documents = self.0.read_documents();
            self.1.cancel();
            documents
        }

        fn maps_integer_keys(&self) -> bool {
            self.0.maps_integer_keys()
        }
    }

    for table in [
        table_with_rows(|rows| Box::new(rows)),
        table_with_shared(true),
        table_with_shared(false),
    ] {
        let control = uqa_storage::read_control::StorageReadControl::with_limit(usize::MAX);
        let cancellation = control.cancellation().clone();
        let mut source = ScoredDocumentSource::new(
            "t",
            Arc::new(CancelOnRead(table, cancellation.clone())),
            ScoredInput::All,
            vec!["key".into()],
            None,
            Some(predicate()),
        )
        .with_index_read_control(control);
        assert!(!cancellation.is_cancelled());
        // The first two rows do not qualify. A second read would eventually
        // return keys 7 and 9 even though the request has been cancelled.
        let result = source.next_physical_batch(2);
        assert!(cancellation.is_cancelled());
        assert!(
            matches!(result, Err(crate::ExecError::SQL(ref error)) if error.sqlstate() == Some("57014")),
            "expected cancellation before the next page, got {result:?}"
        );
    }
}

#[test]
fn direct_shared_scans_fill_demand_across_filtered_input_pages() {
    let mut source = ScoredDocumentSource::new(
        "t",
        table_with_rows(|rows| Box::new(rows)),
        ScoredInput::All,
        vec!["key".into()],
        None,
        Some(predicate()),
    );
    let rows = source.next_physical_batch(2).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].value(0), Some(&Value::Int(7)));
    assert_eq!(rows[1].value(0), Some(&Value::Int(9)));
    assert!(source.next_physical_batch(2).unwrap().is_empty());
}

#[test]
fn shared_physical_pages_retain_only_selected_slots_and_preserve_metadata() {
    for table in [
        table_with_shared(true),
        table_with_rows(|rows| Box::new(rows)),
    ] {
        let mut source = ScoredDocumentSource::new(
            "t",
            table,
            ScoredInput::All,
            vec![
                "key".into(),
                "missing".into(),
                "_doc_id".into(),
                "tableoid".into(),
            ],
            None,
            Some(predicate()),
        )
        .with_table_oid(42);
        let mut ids = Vec::new();
        loop {
            let rows = source
                .next_physical_batch(crate::DEFAULT_BATCH_SIZE)
                .unwrap();
            if rows.is_empty() {
                break;
            }
            assert_eq!(
                rows.capacity(),
                rows.len(),
                "cursor retains unused row slots"
            );
            for row in rows {
                assert_eq!(row.value(1), Some(&Value::Null));
                assert_eq!(row.value(2), row.value(0));
                assert_eq!(row.value(3), Some(&Value::Int(42)));
                ids.push(row.value(0).cloned().unwrap());
            }
        }
        assert_eq!(ids, [Value::Int(7), Value::Int(9)]);
    }
}

#[test]
fn borrowed_local_scan_preserves_lock_identity_and_cancellation() {
    use crate::query::local_table::{LocalTableRowSource, LocalTableScanConfig};
    for shared in [false, true] {
        let cancellation = uqa_core::CancellationToken::new();
        let columns = vec!["key".into(), "missing".into()];
        let mut source = LocalTableRowSource::new(LocalTableScanConfig {
            generated: crate::query::generated::GeneratedCatalog::default(),
            tuple_header_projection:
                crate::query::document_projection::TupleHeaderProjection::ValuesOnly,
            cancellation: cancellation.clone(),
            serializable: None,
            table_name: "t".into(),
            table: table_with_shared(shared),
            column_definitions: Arc::new(Vec::new()).into(),
            columns: columns.clone(),
            schema: columns.clone(),
            physical_schema: crate::RowSchema::new(columns),
            metadata: uqa_sql::plan::source_projection::RelationMetadataProjection::default(),
            table_oid: None,
            predicate: Some(predicate()),
            estimated_cardinality: 5,
            lock_origin: Some(("t".into(), "public.t".into())),
            recheck_pins: None,
            candidates: None,
            command_changes: None,
        });
        assert_eq!(source.next_physical_batch(0).unwrap().len(), 0);
        let rows = source.next_physical_batch(2).unwrap();
        assert_eq!(rows.len(), 2);
        for (row, id) in rows.iter().zip([7, 9]) {
            assert_eq!(row.value(0), Some(&Value::Int(id)));
            assert_eq!(row.value(1), Some(&Value::Null));
            assert_eq!(row.lock_origins()[0].doc_id, id as u64);
        }
        assert_eq!(source.next_physical_batch(1).unwrap().len(), 0);
        cancellation.cancel();
        assert!(source.next_physical_batch(1).is_err());
    }
}

#[test]
fn borrowed_scan_preserves_the_predicate_error_before_provider_cleanup_failure() {
    let predicate = || {
        crate::ProjectedPredicate::compile_with_schema(
            &ScalarExpr::Binary {
                op: BinaryOp::Greater,
                lhs: Box::new(ScalarExpr::Binary {
                    op: BinaryOp::Divide,
                    lhs: Box::new(ScalarExpr::Column("key".into())),
                    rhs: Box::new(ScalarExpr::Literal(Value::Int(0))),
                }),
                rhs: Box::new(ScalarExpr::Literal(Value::Int(0))),
            },
            &crate::RowSchema::new(vec!["key".into()]),
            &[],
        )
        .unwrap()
        .expect("pure arithmetic predicate")
    };
    for table in [
        table_with_cursor(CursorMode::FailOnStop),
        table_with_shared(true),
        table_with_rows(|rows| Box::new(rows)),
    ] {
        let mut source = ScoredDocumentSource::new(
            "t",
            table,
            ScoredInput::All,
            vec!["key".into()],
            None,
            Some(predicate()),
        );
        let error = source.next_physical_batch(2).unwrap_err();
        assert!(error.to_string().contains("division by zero"), "{error}");
    }
    let source = ScoredDocumentSource::new(
        "t",
        table_with_cursor(CursorMode::FailOnStop),
        ScoredInput::All,
        vec!["key".into()],
        None,
        Some(predicate()),
    );
    let error = source
        .materialize_physical_entries(&[
            uqa_core::ScoredEntry {
                doc_id: 1,
                score: 0.0,
            },
            uqa_core::ScoredEntry {
                doc_id: 3,
                score: 0.0,
            },
        ])
        .unwrap_err();
    assert!(error.to_string().contains("division by zero"), "{error}");
}

#[test]
fn borrowed_scored_points_keep_duplicate_ranking_positions() {
    let mut source = ScoredDocumentSource::new(
        "t",
        table(),
        ScoredInput::entries(
            vec![
                uqa_core::ScoredEntry {
                    doc_id: 7,
                    score: 0.9,
                },
                uqa_core::ScoredEntry {
                    doc_id: 3,
                    score: 0.8,
                },
                uqa_core::ScoredEntry {
                    doc_id: 7,
                    score: 0.7,
                },
            ],
            true,
        ),
        vec!["key".into(), "_score".into(), "_doc_id".into()],
        None,
        None,
    );
    let rows = source.next_physical_batch(3).unwrap();
    assert_eq!(rows.len(), 3);
    for (row, (id, score)) in rows.iter().zip([(7, 0.9), (3, 0.8), (7, 0.7)]) {
        assert_eq!(row.value(0), Some(&Value::Int(id)));
        assert_eq!(row.value(1), Some(&Value::Float(score)));
        assert_eq!(row.value(2), Some(&Value::Int(id)));
    }
}

mod point_aggregate;
mod spill;

#[test]
fn count_only_scan_consumes_snapshot_length_without_reading_ids_or_rows() {
    use crate::aggregation::PhysicalAggregateExecutor;
    use crate::query::relational::values::test_support::Services;
    use crate::query::scored_input::{defer_entries, DeferredOrder};
    use crate::{AggregateExecutor, RowSchema};
    use uqa_sql::plan::{RelationalPlan, UnifiedPlan};

    let UnifiedPlan::Query(query) = UnifiedPlan::lower(
        uqa_sql::compile("SELECT pg_catalog.count(*) AS n FROM t")
            .unwrap()
            .remove(0),
    ) else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = query.root else {
        panic!("query block")
    };
    let mut documents = MemoryDocumentStore::new();
    for (id, offset) in [(1, 3), (3, 2), (7, 1)] {
        documents
            .put_stored(
                id,
                StoredDocument::with_metadata(
                    [("body".into(), Value::Str("x".repeat(24 << 10)))].into(),
                    uqa_storage::DocumentMetadata::default()
                        .with_tuple_location(uqa_core::TupleLocation::new(0, offset).unwrap()),
                ),
            )
            .unwrap();
    }
    assert!(!documents.ids_follow_tuple_order());
    // CursorDocuments rejects identity enumeration, point reads and borrowed rows.
    let table = Arc::new(Table(RwLock::new(uqa_storage::StorageHandle::new(
        Box::new(CursorDocuments(documents, CursorMode::Shared)),
    ))));
    let source = ScoredDocumentSource::new("t", table, ScoredInput::All, Vec::new(), None, None);
    let mut scan = defer_entries(source, None, DeferredOrder::Retrieval(None), None).unwrap();
    let mut executor = PhysicalAggregateExecutor::new(
        Arc::new(Services),
        &block,
        &[],
        RowSchema::default(),
        RowSchema::new(vec!["n".into()]),
        1024,
    )
    .unwrap();
    assert!(executor.accepts_cardinality());
    scan.open().unwrap();
    assert!(scan.consume_into_aggregate(&mut executor).unwrap());
    assert!(scan.next().unwrap().is_none());
    let mut output = executor.finish().unwrap();
    let mut rows = output.drain_rows().unwrap();
    let value = rows.next().unwrap().unwrap();
    assert_eq!(value.get("n"), Some(&Value::Int(3)));
    assert!(rows.next().is_none());
    executor.close().unwrap();
    scan.close().unwrap();
}
