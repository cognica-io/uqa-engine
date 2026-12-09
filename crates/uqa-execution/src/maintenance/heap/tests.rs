//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use std::cell::{Cell, RefCell};
use uqa_core::Value;
use uqa_storage::key_value::{KeyValueStorageBackend, MemoryKeyValueStore};

#[derive(Default)]
struct Observation {
    phases: RefCell<Vec<Phase>>,
    scanned: Cell<i64>,
    vacuumed: Cell<i64>,
}

impl ScanProgress for Observation {
    fn begin_relation(&self, _: Option<u32>, _: i64) {
        self.phase(Phase::ScanHeap);
    }

    fn visited_blocks(&self, count: i64) {
        self.scanned.set(count);
    }

    fn end_relation(&self, _: Option<u32>, blocks: i64) {
        self.visited_blocks(blocks);
    }
}

impl VacuumProgress for Observation {
    fn phase(&self, phase: Phase) {
        self.phases.borrow_mut().push(phase);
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
    let mut documents = backend.document_store("items");
    documents
        .put(1, [("v".into(), Value::Int(1))].into())
        .unwrap();
    let visit = |policy| {
        let progress = Observation::default();
        let heap = VacuumHeap {
            name: "items",
            namespace: DocumentIdNamespace {
                object: [1; 16],
                generation: [2; 16],
            },
            documents: documents.snapshot().unwrap(),
            backend: Some(&backend),
        };
        assert_eq!(
            heap.collect(policy, Some((&progress, 1)), &reads).unwrap(),
            1
        );
        assert_eq!(progress.vacuumed.get(), 1);
        progress.phases.into_inner()
    };

    assert_eq!(
        visit(IndexCleanup::On),
        [Phase::ScanHeap, Phase::FinalCleanup]
    );
    backend
        .replace_btree_index("items", &"v".into(), &[(1, Value::Int(1))])
        .unwrap();
    assert_eq!(
        visit(IndexCleanup::Off),
        [Phase::ScanHeap, Phase::FinalCleanup]
    );
    assert_eq!(
        visit(IndexCleanup::On),
        [Phase::ScanHeap, Phase::CleanUpIndexes, Phase::FinalCleanup]
    );
}
