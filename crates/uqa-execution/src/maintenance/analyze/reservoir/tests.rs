//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Candidate discovery must not read the tuple headers of discarded rows.

use super::super::values::{RelationSample, SampleProgress};
use super::*;
use std::{cell::RefCell, sync::Mutex};
use uqa_storage::{DocumentMetadata, StoredDocument, TupleLocation};

struct Rows {
    ordered: bool,
    count: usize,
    headers: Mutex<Vec<DocId>>,
}

impl Rows {
    fn location(&self, id: DocId) -> TupleLocation {
        // Adjacent tuple positions share a block. Updates can reverse the original order.
        let ordinal = usize::try_from(id).unwrap();
        let slot = if self.ordered {
            ordinal - 1
        } else {
            self.count - ordinal
        };
        TupleLocation::new(
            u32::try_from(slot / 2).unwrap(),
            u16::try_from(slot % 2 + 1).unwrap(),
        )
        .unwrap()
    }
}

impl DocumentStore for Rows {
    fn put_stored(&mut self, _: DocId, _: StoredDocument) -> StorageBackendResult<()> {
        unreachable!()
    }
    fn get_stored(&self, _: DocId) -> StorageBackendResult<Option<StoredDocument>> {
        panic!("selecting the reservoir must not load a body")
    }
    fn get_metadata(&self, id: DocId) -> StorageBackendResult<Option<DocumentMetadata>> {
        self.headers.lock().unwrap().push(id);
        Ok(Some(
            DocumentMetadata::default().with_tuple_location(self.location(id)),
        ))
    }
    fn delete(&mut self, _: DocId) -> StorageBackendResult<()> {
        unreachable!()
    }
    fn clear(&mut self) -> StorageBackendResult<()> {
        unreachable!()
    }
    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        panic!("sampling must page document identities")
    }
    fn next_doc_ids(&self, after: Option<DocId>, limit: usize) -> StorageBackendResult<Vec<DocId>> {
        Ok(
            (after.unwrap_or_default() + 1..=DocId::try_from(self.count).unwrap())
                .take(limit)
                .collect(),
        )
    }
    fn ids_follow_tuple_order(&self) -> bool {
        self.ordered
    }
    fn len(&self) -> StorageBackendResult<usize> {
        Ok(self.count)
    }
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        unreachable!()
    }
}

struct Report {
    child: Option<u32>,
    blocks: i64,
    visited: i64,
    finished: bool,
}

#[derive(Default)]
struct Progress(RefCell<Vec<Report>>);
impl SampleProgress for Progress {
    fn begin_relation(&self, child: Option<u32>, blocks: i64) {
        self.0.borrow_mut().push(Report {
            child,
            blocks,
            visited: 0,
            finished: false,
        });
    }
    fn visited_blocks(&self, count: i64) {
        let mut reports = self.0.borrow_mut();
        let report = reports.last_mut().unwrap();
        assert!(!report.finished && report.visited < count && count <= report.blocks);
        report.visited = count;
    }
    fn end_relation(&self, child: Option<u32>, blocks: i64) {
        let mut reports = self.0.borrow_mut();
        let report = reports.last_mut().unwrap();
        assert_eq!(
            (report.child, report.blocks, report.finished),
            (child, blocks, false)
        );
        report.finished = true;
    }
}

#[test]
fn only_reservoir_members_need_positions_even_with_progress() {
    let counts = [SAMPLE_ROWS + 7, 0, SAMPLE_ROWS * 2 + 1];
    let stores = counts.map(|count| {
        Arc::new(Rows {
            ordered: false,
            count,
            headers: Mutex::default(),
        })
    });
    let progress = Progress::default();
    let sources = stores.iter().enumerate().map(|(member, store)| {
        Ok(AnalyzeSource {
            store: store.clone(),
            sample: Some(RelationSample {
                observer: &progress,
                child: Some(u32::try_from(member + 1).unwrap()),
                blocks: i64::try_from(store.count.div_ceil(2)).unwrap(),
            }),
        })
    });
    let sample = sample_relations(
        sources,
        64 * 1024,
        ProductionControl::uncontrolled(),
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(
        sample.population,
        u64::try_from(counts.iter().sum::<usize>()).unwrap()
    );
    assert_eq!(sample.len(), SAMPLE_ROWS);
    let reports = progress.0.borrow();
    assert_eq!(reports.len(), counts.len());
    for (member, store) in stores.iter().enumerate() {
        let ids = sample.relation_ids(member).collect::<Vec<_>>();
        assert!(ids.windows(2).all(|pair| pair[0] > pair[1]));
        let mut headers = store.headers.lock().unwrap().clone();
        assert_eq!(headers.len(), ids.len(), "header reads for member {member}");
        headers.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(headers, ids);
        let blocks = ids
            .iter()
            .map(|&id| store.location(id).block())
            .collect::<std::collections::BTreeSet<_>>();
        let report = &reports[member];
        assert_eq!(report.child, Some(u32::try_from(member + 1).unwrap()));
        assert_eq!(report.visited, i64::try_from(blocks.len()).unwrap());
        assert!(report.finished);
    }
}

#[test]
fn ordered_samples_read_headers_only_until_progress_covers_every_block() {
    let progress = Progress::default();
    for (blocks, expected) in [(0, &[][..]), (1, &[][..]), (2, &[1, 2, 3][..])] {
        let count = usize::try_from(blocks).unwrap() * 2;
        let store = Rows {
            ordered: true,
            count,
            headers: Mutex::default(),
        };
        let mut rows = [(0, 1), (0, 2), (0, 3), (0, 4)];
        let original = rows;
        let report = RelationSample {
            observer: &progress,
            child: None,
            blocks,
        };
        for sample in [None, Some(&report)] {
            order_member(
                &store,
                sample,
                &mut rows[..count],
                0,
                ProductionControl::uncontrolled(),
                &CancellationToken::new(),
            )
            .unwrap();
            assert_eq!(rows, original);
            if sample.is_none() {
                assert!(store.headers.lock().unwrap().is_empty());
            }
        }
        assert_eq!(*store.headers.lock().unwrap(), expected);
        let reports = progress.0.borrow();
        let last = reports.last().unwrap();
        assert_eq!(last.visited, blocks);
        assert!(last.finished);
    }
}
