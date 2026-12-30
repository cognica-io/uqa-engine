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
    dead: Cell<i64>,
    cycles: RefCell<Vec<i64>>,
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
        assert!(matches!(
            self.phases.borrow().last(),
            Some(Phase::CleanUpIndexes | Phase::VacuumIndexes)
        ));
        let mut counts = self.index_counts.borrow_mut();
        let &(total, completed) = counts.last().unwrap();
        assert!(completed < total);
        counts.push((total, completed + 1));
    }

    fn dead_items(&self, count: i64, bytes: i64) {
        assert!(bytes >= count * i64::try_from(size_of::<uqa_core::TupleLocation>()).unwrap());
        self.dead.set(count);
    }

    fn index_vacuum_finished(&self) {
        self.cycles.borrow_mut().push(self.dead.get());
    }

    fn vacuuming_block(&self, block: u32) {
        self.vacuumed.set(i64::from(block));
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
            blocks: 1,
            namespace: DocumentIdNamespace {
                object: [1; 16],
                generation: [2; 16],
            },
            backend: Some(&backend),
            versions: None,
            visibility: None,
            directory: None,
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
            .unwrap()
            .rows,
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
        blocks: 2,
        namespace,
        backend: None,
        versions: Some(versions.scan_records(namespace, &reads).unwrap()),
        visibility: None,
        directory: None,
        columns: &[],
    };
    let population = heap
        .collect(
            Arc::new(uqa_storage::document_store::MemoryDocumentStore::new()),
            IndexCleanup::Off,
            || unreachable!(),
            Some((&progress, 2)),
            &reads,
        )
        .unwrap();
    assert_eq!(
        (population.rows, population.pages, population.visible),
        (0, 2, 0)
    );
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
            blocks: 1,
            namespace: DocumentIdNamespace {
                object: [1; 16],
                generation: [2; 16],
            },
            backend: None,
            versions: Some(Box::new(Scan { offset: 0 })),
            visibility: None,
            directory: None,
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

#[test]
fn auto_cleanup_uses_the_whole_block_threshold() {
    for (blocks, remove) in [(51, true), (99, true), (100, false)] {
        check_index_vacuum(blocks, 1, 4096, remove);
    }
}

#[test]
fn filling_the_tid_store_runs_each_index_cycle_before_resuming_the_heap() {
    check_index_vacuum(100, 128, 64, true);
}

fn check_index_vacuum(blocks: u32, pointers: u16, bytes: usize, remove: bool) {
    use uqa_storage::{
        memory_capture::MemoryCaptureCell,
        mvcc::{
            HeapPrune, MemoryTupleVersions, TupleVersionDirectory, TupleVersionMarks,
            TupleVersionOrigin, TupleVersionRecord,
        },
        TupleLocation,
    };
    let namespace = DocumentIdNamespace {
        object: [1; 16],
        generation: [2; 16],
    };
    let setup = StorageReadControl::with_limit(1 << 20);
    let mut versions = MemoryTupleVersions::new(setup.memory());
    versions
        .restore_allocation(namespace, TupleLocation::new(blocks - 1, 1))
        .unwrap();
    let items: Vec<_> = (1..=pointers)
        .map(|offset| {
            let location = TupleLocation::new(0, offset).unwrap();
            let origin = TupleVersionOrigin {
                document: u64::from(offset),
                xmin: Some(3),
            };
            versions
                .prepare_installation(namespace, location, origin, None)
                .unwrap()();
            (location, TupleVersionRecord::Dead)
        })
        .collect();
    let directory = MemoryCaptureCell::new(versions);
    for &(location, _) in &items {
        let record = directory
            .read_record(namespace, location, &setup)
            .unwrap()
            .unwrap();
        assert!(directory
            .prune_record(namespace, location, record, HeapPrune::MarkDead, &setup)
            .unwrap());
    }
    let indexes = PhysicalIndexCache::default()
        .bind(RetainedValue::new(index_rows([btree_index(
            "key",
            1,
            vec![IndexKey::Column("v".into())],
            &[],
        )])))
        .unwrap();
    let heap = VacuumHeap {
        name: "public.t",
        blocks: i64::from(blocks),
        namespace,
        backend: None,
        versions: None,
        visibility: None,
        directory: Some(&directory),
        columns: &[],
    };
    let reads = StorageReadControl::with_limit(bytes);
    let progress = Observation::default();
    let mut work = DeadItems::new(
        &heap,
        &directory,
        &indexes,
        IndexCleanup::Auto,
        Some(&progress),
        &reads,
    );
    work.visit(&items).unwrap();
    assert_eq!(work.finish(0).unwrap(), (remove, 0));
    let cycles = progress.cycles.into_inner();
    if remove {
        assert_eq!(cycles.iter().sum::<i64>(), i64::from(pointers));
        assert_eq!(cycles.len() > 1, pointers > 1);
    } else {
        assert!(cycles.is_empty());
    }
    for (location, dead) in items {
        assert_eq!(
            directory.read_record(namespace, location, &setup).unwrap(),
            (!remove).then_some(dead)
        );
    }
}
