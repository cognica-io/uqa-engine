//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::catalog::{
    index::physical::PhysicalIndexCache,
    test_support::{btree_index, index_rows},
};
use std::cell::{Cell, RefCell};
use uqa_core::{memory::RetainedValue, Value};
use uqa_sql::ast::IndexKey;
use uqa_storage::key_value::{KeyValueStorageBackend, MemoryKeyValueStore};

#[derive(Default)]
struct Observation {
    phases: RefCell<Vec<Phase>>,
    index_counts: RefCell<Vec<(i64, i64)>>,
    scanned: Cell<i64>,
    scanned_batches: RefCell<Vec<i64>>,
    completed_blocks: Cell<Option<i64>>,
    vacuumed: Cell<i64>,
}

impl ScanProgress for Observation {
    fn begin_relation(&self, _: Option<u32>, _: i64) {
        self.phase(Phase::ScanHeap, 0);
    }

    fn visited_blocks(&self, count: i64) {
        self.scanned_batches.borrow_mut().push(count);
        self.scanned.set(count);
    }

    fn end_relation(&self, _: Option<u32>, blocks: i64) {
        self.completed_blocks.set(Some(blocks));
        self.scanned.set(blocks);
    }
}

impl VacuumProgress for Observation {
    fn phase(&self, phase: Phase, indexes: i64) {
        self.phases.borrow_mut().push(phase);
        self.index_counts.borrow_mut().push((indexes, 0));
    }

    fn index_cleaned(&self) {
        assert_eq!(self.phases.borrow().last(), Some(&Phase::CleanUpIndexes));
        let mut counts = self.index_counts.borrow_mut();
        let &(total, completed) = counts.last().unwrap();
        assert!(completed < total);
        counts.push((total, completed + 1));
    }

    fn heap_reclaimed(&self) {
        assert_eq!(self.phases.borrow().last(), Some(&Phase::ScanHeap));
        self.vacuumed.set(self.scanned.get());
    }
}

#[test]
fn first_heap_pass_prunes_without_entering_a_second_heap_vacuum() {
    let reads = StorageReadControl::with_limit(1 << 20);
    let backend = KeyValueStorageBackend::new(Arc::new(MemoryKeyValueStore::new()));
    let name = "public.t";
    let mut documents = backend.document_store(name);
    documents
        .put(1, [("v".into(), Value::Int(1))].into())
        .unwrap();
    let visit = |policy, indexes: &Arc<PhysicalIndexDefinitions>| {
        let progress = Observation::default();
        let heap = VacuumHeap {
            name,
            namespace: DocumentIdNamespace {
                object: [1; 16],
                generation: [2; 16],
            },
            backend: Some(&backend),
            versions: None,
            columns: &[],
        };
        assert_eq!(
            heap.collect(
                documents.snapshot().unwrap(),
                policy,
                || {
                    assert_ne!(policy, IndexCleanup::Off);
                    Ok(Arc::clone(indexes))
                },
                Some((&progress, 1)),
                &reads
            )
            .unwrap(),
            1
        );
        assert_eq!(progress.vacuumed.get(), 1);
        (
            progress.phases.into_inner(),
            progress.index_counts.into_inner(),
        )
    };

    let empty = Arc::default();
    assert_eq!(
        visit(IndexCleanup::On, &empty),
        (
            vec![Phase::ScanHeap, Phase::FinalCleanup],
            vec![(0, 0), (0, 0)]
        )
    );
    backend
        .replace_btree_index(name, &"v".into(), &[(1, Value::Int(1))])
        .unwrap();
    let index = |name, key| btree_index(name, key, vec![IndexKey::Column("v".into())], &[]);
    let mut other = index("neighbor", 3);
    other.table_name = "public.other".into();
    let definitions = PhysicalIndexCache::default()
        .bind(RetainedValue::new(index_rows([
            index("first", 1),
            index("same_column", 2),
            other,
        ])))
        .unwrap();
    assert_eq!(
        visit(IndexCleanup::Off, &definitions),
        visit(IndexCleanup::On, &empty)
    );
    assert_eq!(
        visit(IndexCleanup::On, &definitions),
        (
            vec![Phase::ScanHeap, Phase::CleanUpIndexes, Phase::FinalCleanup],
            vec![(0, 0), (2, 0), (2, 1), (2, 2), (0, 0)]
        )
    );
}

#[test]
fn a_heap_with_no_visible_rows_reports_physical_block_progress_before_cleanup() {
    use uqa_storage::{
        memory_capture::MemoryCaptureCell,
        mvcc::{MemoryTupleVersions, TupleVersionDirectory, TupleVersionOrigin},
        TupleLocation,
    };
    let reads = StorageReadControl::with_limit(1 << 20);
    let namespace = DocumentIdNamespace {
        object: [1; 16],
        generation: [2; 16],
    };
    let mut versions = MemoryTupleVersions::new(reads.memory());
    let end = TupleLocation::new(1, 1).unwrap();
    versions.restore_allocation(namespace, Some(end)).unwrap();
    let first_page = (1..=super::super::scan::ROW_BATCH)
        .map(|offset| TupleLocation::new(0, u16::try_from(offset).unwrap()).unwrap());
    for location in first_page.chain(std::iter::once(end)) {
        let origin = TupleVersionOrigin {
            document: u64::from(location.offset()),
            xmin: Some(3),
        };
        versions
            .prepare_installation(namespace, location, origin, None)
            .unwrap()();
    }
    let versions = MemoryCaptureCell::new(versions);
    let progress = Observation::default();
    let heap = VacuumHeap {
        name: "public.empty",
        namespace,
        backend: None,
        versions: Some(versions.scan_records(namespace, &reads).unwrap()),
        columns: &[],
    };
    let rows = heap
        .collect(
            Arc::new(uqa_storage::document_store::MemoryDocumentStore::new()),
            IndexCleanup::Off,
            || unreachable!(),
            Some((&progress, 2)),
            &reads,
        )
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(*progress.scanned_batches.borrow(), [1, 2]);
    assert_eq!(progress.completed_blocks.get(), Some(2));
    assert_eq!(progress.vacuumed.get(), 2);
}

#[test]
fn vacuum_propagates_a_late_heap_read_error_with_or_without_progress() {
    use std::num::NonZeroUsize;
    use uqa_storage::mvcc::{
        TupleVersionOrigin, TupleVersionRecord, TupleVersionScan, TupleVersionVisitor,
    };
    use uqa_storage::TupleLocation;

    struct Scan {
        offset: u16,
    }

    impl TupleVersionScan for Scan {
        fn visit_next(
            &mut self,
            limit: NonZeroUsize,
            _: &StorageReadControl,
            visit: &mut TupleVersionVisitor<'_>,
        ) -> StorageBackendResult<bool> {
            for _ in 0..limit.get() {
                self.offset += 1;
                if usize::from(self.offset) > super::super::scan::ROW_BATCH {
                    return Err(StorageBackendError::Other(
                        "unreadable trailing heap tuple".into(),
                    ));
                }
                let location = TupleLocation::new(0, self.offset).unwrap();
                if !visit(
                    location,
                    TupleVersionRecord::Installed(TupleVersionOrigin {
                        document: u64::from(self.offset),
                        xmin: Some(3),
                    }),
                )? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }

    let reads = StorageReadControl::with_limit(1 << 20);
    let progress = Observation::default();
    for observer in [Some((&progress as &dyn VacuumProgress, 1)), None] {
        let heap = VacuumHeap {
            name: "public.t",
            namespace: DocumentIdNamespace {
                object: [1; 16],
                generation: [2; 16],
            },
            backend: None,
            versions: Some(Box::new(Scan { offset: 0 })),
            columns: &[],
        };
        let error = heap
            .collect(
                Arc::new(uqa_storage::document_store::MemoryDocumentStore::new()),
                IndexCleanup::Off,
                || unreachable!(),
                observer,
                &reads,
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("unreadable trailing heap tuple"),
            "{error}"
        );
        assert_eq!(progress.completed_blocks.get(), None);
    }
}
