//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_storage::document_store::MemoryDocumentStore;

#[test]
fn scan_counts_distinct_tuple_blocks_across_out_of_order_and_repeated_locations() {
    use std::cell::RefCell;
    use uqa_storage::{DocumentMetadata, StoredDocument, TupleLocation};

    #[derive(Debug, PartialEq)]
    enum Event {
        Begin(Option<u32>, i64),
        Blocks(i64),
        End(Option<u32>, i64),
    }
    struct Observer(RefCell<Vec<Event>>);
    impl SampleProgress for Observer {
        fn begin_relation(&self, child: Option<u32>, blocks: i64) {
            self.0.borrow_mut().push(Event::Begin(child, blocks));
        }
        fn visited_blocks(&self, count: i64) {
            self.0.borrow_mut().push(Event::Blocks(count));
        }
        fn end_relation(&self, child: Option<u32>, blocks: i64) {
            self.0.borrow_mut().push(Event::End(child, blocks));
        }
    }

    let mut documents = MemoryDocumentStore::new();
    for (id, block, offset) in [(1, 2, 1), (2, 0, 1), (3, 2, 2), (4, 1, 1)] {
        documents
            .put_stored(
                id,
                StoredDocument::with_metadata(
                    uqa_storage::document_store::Document::new(),
                    DocumentMetadata::default()
                        .with_tuple_location(TupleLocation::new(block, offset).unwrap()),
                ),
            )
            .unwrap();
    }
    let sink = Observer(RefCell::default());
    let source = AnalyzeSource {
        store: documents.snapshot().unwrap(),
        sample: Some(RelationSample {
            observer: &sink,
            child: Some(7),
            blocks: 3,
        }),
    };
    let cancelled = CancellationToken::new();
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let mut received = Vec::new();
    source
        .visit_id_batches(1, &cancelled, control, |ids| {
            received.extend_from_slice(ids);
            Ok(())
        })
        .unwrap();
    assert_eq!(received, [1, 2, 3, 4]);
    assert_eq!(
        *sink.0.borrow(),
        [
            Event::Begin(Some(7), 3),
            Event::Blocks(1),
            Event::Blocks(2),
            Event::Blocks(3),
            Event::End(Some(7), 3)
        ]
    );

    sink.0.borrow_mut().clear();
    let error = source
        .visit_id_batches(1, &cancelled, control, |_| {
            cancelled.cancel();
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("57014"));
    assert!(!sink
        .0
        .borrow()
        .iter()
        .any(|event| matches!(event, Event::End(..))));
}

#[test]
fn analyze_capture_bounds_complete_population_and_keeps_column_order() {
    let mut documents = MemoryDocumentStore::new();
    for id in 0..32_768 {
        documents
            .put(
                id,
                [
                    ("id".into(), Value::Int(i64::try_from(32_767 - id).unwrap())),
                    ("body".into(), Value::Str("alpha beta".into())),
                ]
                .into(),
            )
            .unwrap();
    }
    let snapshot = documents.snapshot().unwrap();
    let allocated = allocation_counter::measure(|| {
        let observations = collect_values(
            [Ok(Arc::clone(&snapshot))],
            &["id".into(), "body".into()],
            64 * 1024,
            &CancellationToken::new(),
            |_| true,
        )
        .unwrap();
        assert_eq!(observations.row_count, 32_768);
        assert!(observations.counts.iter().all(|counts| {
            counts.nulls == 0 && counts.omitted == 0 && counts.comparable == 32_768
        }));
        let mut values = observations.values;
        for id in 0..32_768 {
            assert_eq!(values.next().unwrap().unwrap(), (0, Value::Int(id)));
        }
        for _ in 0..32_768 {
            assert_eq!(
                values.next().unwrap().unwrap(),
                (1, Value::Str("alpha beta".into()))
            );
        }
        assert!(values.next().is_none());
    });
    assert!(allocated.bytes_max < 2 * 1024 * 1024, "{allocated:?}");
}

#[test]
fn analyze_capture_preserves_hierarchy_null_and_omission_counts() {
    let mut first = MemoryDocumentStore::new();
    first
        .put(u64::MAX, [("v".into(), Value::Int(7))].into())
        .unwrap();
    let mut second = MemoryDocumentStore::new();
    second
        .put(0, [("v".into(), Value::Str("omitted".into()))].into())
        .unwrap();
    second.put(2, [("v".into(), Value::Null)].into()).unwrap();
    let first_snapshot = first.snapshot().unwrap();
    first
        .put(u64::MAX, [("v".into(), Value::Int(9))].into())
        .unwrap();
    let observed = collect_values(
        [Ok(first_snapshot), second.snapshot()],
        &["v".into()],
        0,
        &CancellationToken::new(),
        |value| !matches!(value, Value::Str(_)),
    )
    .unwrap();
    assert_eq!(observed.row_count, 3);
    assert_eq!(observed.counts[0].nulls, 1);
    assert_eq!(observed.counts[0].omitted, 1);
    assert_eq!(observed.counts[0].comparable, 1);
    let values = observed.values.collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(values, vec![(0, Value::Int(7))]);
}

#[test]
fn analyze_capture_checks_cancellation_before_snapshot_and_distribution_reads() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();
    let source = std::iter::from_fn(|| -> Option<StorageBackendResult<Arc<dyn DocumentStore>>> {
        panic!("cancelled collection must not acquire a snapshot")
    });
    assert_eq!(
        collect_values(source, &[], 0, &cancellation, |_| true)
            .err()
            .unwrap()
            .sqlstate(),
        Some("57014"),
    );
    cancellation.reset();
    let mut documents = MemoryDocumentStore::new();
    documents
        .put(1, [("v".into(), Value::Int(1))].into())
        .unwrap();
    let mut observed = collect_values(
        [documents.snapshot()],
        &["v".into()],
        0,
        &cancellation,
        |_| true,
    )
    .unwrap();
    cancellation.cancel();
    assert_eq!(
        observed.values.next().unwrap().unwrap_err().sqlstate(),
        Some("57014")
    );
}
