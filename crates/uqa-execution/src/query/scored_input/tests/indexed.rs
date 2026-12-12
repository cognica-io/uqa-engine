//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::{ScoredDocumentSource, ScoredInput};
use crate::query::table_read::TableRead;
use parking_lot::{RwLock, RwLockReadGuard};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use uqa_core::{DocId, Value};
use uqa_sql::SQLError;
use uqa_storage::{read_control::StorageReadControl, DocumentStore, MemoryDocumentStore};

struct Table {
    documents: RwLock<uqa_storage::StorageHandle<dyn DocumentStore>>,
    guard: RwLock<()>,
    value: Value,
    reads: AtomicUsize,
    fail_after: bool,
    index_available: bool,
}

impl TableRead for Table {
    fn column_definitions(&self) -> Vec<uqa_sql::ast::ColumnDef> {
        Vec::new()
    }
    fn read_documents(&self) -> RwLockReadGuard<'_, uqa_storage::StorageHandle<dyn DocumentStore>> {
        self.documents.read()
    }
    fn maps_integer_keys(&self) -> bool {
        false
    }
    fn for_each_indexed_fields(
        &self,
        ids: &[DocId],
        fields: &[&str],
        control: &StorageReadControl,
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> Result<Option<usize>, SQLError> {
        assert_eq!(fields, ["key"]);
        if !self.index_available {
            return Ok(None);
        }
        let _guard = self.guard.read();
        let mut count = 0;
        for &id in ids {
            control
                .check()
                .map_err(|error| crate::storage_errors::storage_error("fixture", &error))?;
            count += 1;
            self.reads.fetch_add(1, Ordering::Relaxed);
            if !visitor(id, true, &[&self.value]) {
                break;
            }
        }
        if self.fail_after {
            return Err(SQLError::Routine {
                sqlstate: "53200".into(),
                message: "late read".into(),
            });
        }
        Ok(Some(count))
    }
}

fn fixture(fail_after: bool) -> (Arc<Table>, ScoredDocumentSource) {
    let table = Arc::new(Table {
        documents: RwLock::new(uqa_storage::StorageHandle::new(Box::new(
            MemoryDocumentStore::new(),
        ))),
        guard: RwLock::new(()),
        value: Value::Str("x".repeat(8192)),
        reads: AtomicUsize::new(0),
        fail_after,
        index_available: true,
    });
    let source = ScoredDocumentSource::new(
        "indexed",
        table.clone(),
        ScoredInput::All,
        vec!["key".into()],
        None,
        None,
    )
    .with_scan_batch_bytes(64 * 1024)
    .with_index_only(true);
    (table, source)
}

#[test]
fn index_only_reentrant_projection_captures_all_reads_with_bounded_payload() {
    let (table, source) = fixture(false);
    let ids = (0..256).collect::<Vec<_>>();
    let mut visited = 0;
    let allocation = allocation_counter::measure(|| {
        assert_eq!(
            source
                .for_each_indexed_entry(&ids, &["key"], false, &mut |id, exists, values| {
                    assert!(
                        table.guard.try_write().is_some(),
                        "index guard retained across consumer"
                    );
                    assert_eq!(table.reads.load(Ordering::Relaxed), ids.len());
                    assert_eq!(id, ids[visited]);
                    assert!(exists);
                    assert_eq!(values, [&table.value]);
                    visited += 1;
                    true
                })
                .unwrap(),
            Some(ids.len())
        );
    });
    assert_eq!(visited, 256);
    assert!(allocation.bytes_max < 512 * 1024, "{allocation:?}");
}

#[test]
fn index_only_reentrant_projection_keeps_late_read_errors_before_consumers() {
    let (_, source) = fixture(true);
    let error = source
        .for_each_indexed_entry(&[u64::MAX, 1], &["key"], false, &mut |_, _, _| {
            panic!("all reads must finish before invoking a reentrant consumer")
        })
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("53200"));
}

#[test]
fn selected_identity_rechecks_retain_only_pinned_support_and_preserve_pin_order() {
    use crate::{query::SelectedIds, row_locks::recheck::RecheckDoc};
    let token = uqa_core::CancellationToken::new();
    let selected = SelectedIds::capture((0..65_536).map(Ok), 64 * 1024, &token).unwrap();
    let (table, _) = fixture(false);
    let source = ScoredDocumentSource::new(
        "indexed",
        table,
        ScoredInput::Candidates(selected),
        vec!["key".into()],
        Some("key".into()),
        None,
    );
    let pins = Arc::new(
        [65_535, u64::MAX, 0]
            .into_iter()
            .map(|doc_id| RecheckDoc {
                doc_id,
                document: None,
            })
            .collect(),
    );
    let allocation = allocation_counter::measure(|| {
        let mut source = source.with_recheck_pins(Some(pins)).unwrap();
        assert!(crate::RowSource::output_ordering(&source).is_empty());
        let entries = source.next_entries(16).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.doc_id, entry.score))
                .collect::<Vec<_>>(),
            [(65_535, 0.0), (0, 0.0)]
        );
        assert!(source.next_entries(16).unwrap().is_empty());
    });
    assert!(allocation.bytes_max < 512 * 1024, "{allocation:?}");
}

#[test]
fn selected_identity_recheck_propagates_cursor_errors() {
    use crate::{query::SelectedIds, row_locks::recheck::RecheckDoc};
    let token = uqa_core::CancellationToken::new();
    let selected = SelectedIds::capture([Ok(1)], 0, &token).unwrap();
    let (table, _) = fixture(false);
    let source = ScoredDocumentSource::new(
        "indexed",
        table,
        ScoredInput::Candidates(selected),
        vec!["key".into()],
        None,
        None,
    );
    token.cancel();
    let error = source
        .with_recheck_pins(Some(Arc::new(vec![RecheckDoc {
            doc_id: 1,
            document: None,
        }])))
        .err()
        .expect("cancelled recheck");
    assert_eq!(error.sqlstate(), Some("57014"));
}

#[test]
fn index_entries_charge_heap_fetches_only_when_the_covering_read_declines() {
    use crate::cumulative::{access::ScanSource, DatabaseStatistics, SessionStatistics};
    use crate::{query::SelectedIds, RowSource};
    use uqa_core::catalog_identity::CatalogObjectIdentity;
    use uqa_sql::semantics::parameters::statistics::StatisticsFetch;

    let owner = CatalogObjectIdentity {
        oid: 73,
        object_id: [2; 16],
    };
    for available in [true, false] {
        let (mut table, _) = fixture(false);
        let state = Arc::get_mut(&mut table).unwrap();
        state.index_available = available;
        let mut documents = MemoryDocumentStore::new();
        documents
            .put(1, [("key".into(), state.value.clone())].into())
            .unwrap();
        *state.documents.write() = uqa_storage::StorageHandle::new(Box::new(documents));
        let session = SessionStatistics::default();
        let database = DatabaseStatistics::default();
        let scan = session
            .relation_scan(&database, owner, ScanSource::Index(owner))
            .unwrap();
        let control = uqa_core::CancellationToken::new();
        let ids = SelectedIds::capture([Ok(1)].into_iter(), 64 * 1024, &control).unwrap();
        let mut source = ScoredDocumentSource::new(
            "indexed",
            table.clone(),
            ScoredInput::Candidates(ids),
            vec!["key".into()],
            None,
            None,
        )
        .with_index_only(true)
        .with_scan_statistics(scan);

        assert_eq!(source.next_row().unwrap().unwrap()["key"], table.value);
        assert!(source.next_row().unwrap().is_none());
        let counts = session
            .view(&database, StatisticsFetch::None)
            .pending_access(u32::try_from(owner.oid).unwrap());
        assert_eq!(table.reads.load(Ordering::Relaxed), usize::from(available));
        assert_eq!(
            (counts.scans, counts.returned, counts.fetched),
            (1, 1, i64::from(!available))
        );
    }
}
