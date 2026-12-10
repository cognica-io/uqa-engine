//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan one retained relation for maintenance and report its distinct logical tuple blocks.

use std::sync::Arc;
use uqa_core::{
    memory::{ProductionControl, ProductionMap},
    CancellationToken, DocId, ValueRetentionError,
};
use uqa_sql::SQLError;
use uqa_storage::{
    document_store::identifiers::DocumentIdNamespace, mvcc::TupleVersionDirectory,
    read_control::StorageReadControl, DocumentStore,
};

pub(super) const ROW_BATCH: usize = 128;

/// Report the logical tuple blocks visited by a scan of one table or inheritance member.
pub trait ScanProgress {
    fn begin_relation(&self, child: Option<u32>, blocks: i64);
    fn visited_blocks(&self, count: i64);
    fn end_relation(&self, child: Option<u32>, blocks: i64);
}

pub struct RelationProgress<'a> {
    pub observer: &'a dyn ScanProgress,
    pub child: Option<u32>,
    pub blocks: i64,
}

pub struct RelationScan<'a> {
    pub store: Arc<dyn DocumentStore>,
    pub sample: Option<RelationProgress<'a>>,
}

/// Count each logical block once even when physical headers and visible documents visit it in different orders.
struct VisitedBlocks<'a> {
    total: i64,
    count: i64,
    seen: ProductionMap<'a, u32, ()>,
}

impl VisitedBlocks<'_> {
    fn visit(&mut self, block: u32) -> Result<(), ValueRetentionError> {
        if self.count < self.total
            && i64::from(block) < self.total
            && (self.total == 1 || self.seen.get(&block).is_none())
        {
            if self.total > 1 {
                self.seen.insert_copy(block, ())?;
            }
            self.count += 1;
        }
        Ok(())
    }
}

impl RelationScan<'_> {
    /// Count visible documents and include occupied physical blocks when reporting the heap scan.
    pub(super) fn count_heap_rows(
        &self,
        reads: &StorageReadControl,
        directory: Option<(DocumentIdNamespace, &dyn TupleVersionDirectory)>,
    ) -> Result<u64, SQLError> {
        let mut count = 0_u64;
        self.visit_batches(
            ROW_BATCH,
            reads.cancellation(),
            reads.production_control(),
            directory.map(|(table, directory)| (table, directory, reads)),
            |ids| {
                count = count.checked_add(ids.len() as u64).ok_or_else(|| {
                    SQLError::Internal("maintenance row count exceeds u64".into())
                })?;
                Ok(())
            },
        )?;
        Ok(count)
    }

    /// Visit this retained relation in document order. Publish each batch after its consumer accepts it.
    pub fn visit_id_batches(
        &self,
        batch_size: usize,
        cancellation: &CancellationToken,
        control: uqa_core::memory::ProductionControl<'_>,
        visit: impl FnMut(&[DocId]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.visit_batches(batch_size, cancellation, control, None, visit)
    }

    fn visit_batches(
        &self,
        batch_size: usize,
        cancellation: &CancellationToken,
        control: ProductionControl<'_>,
        directory: Option<(
            DocumentIdNamespace,
            &dyn TupleVersionDirectory,
            &StorageReadControl,
        )>,
        mut visit: impl FnMut(&[DocId]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut visited = VisitedBlocks {
            total: self.sample.as_ref().map_or(0, |sample| sample.blocks),
            count: 0,
            seen: ProductionMap::new(control),
        };
        if let Some(sample) = &self.sample {
            sample.observer.begin_relation(sample.child, sample.blocks);
            if let Some((table, directory, reads)) = directory.filter(|_| sample.blocks > 0) {
                let error = |error| {
                    crate::storage_errors::storage_error("scan installed heap tuples", &error)
                };
                let mut scan = directory.scan_records(table, reads).map_err(error)?;
                let limit =
                    std::num::NonZeroUsize::new(ROW_BATCH).expect("a heap scan page contains rows");
                loop {
                    let previous = visited.count;
                    let more = scan
                        .visit_next(limit, reads, &mut |location, _| {
                            visited.visit(location.block())?;
                            Ok(true)
                        })
                        .map_err(error)?;
                    if visited.count != previous {
                        sample.observer.visited_blocks(visited.count);
                    }
                    if !more || visited.count == visited.total {
                        break;
                    }
                }
            }
        }
        let mut after = None;
        loop {
            cancellation.check()?;
            control.check()?;
            let ids = self
                .store
                .next_doc_ids(after, batch_size)
                .map_err(|error| {
                    crate::storage_errors::storage_error("scan maintenance relation", &error)
                })?;
            let Some(last) = ids.last() else { break };
            after = Some(*last);
            visit(&ids)?;
            if let Some(sample) = self
                .sample
                .as_ref()
                .filter(|_| visited.count < visited.total)
            {
                let previous = visited.count;
                if visited.total == 1 {
                    visited.visit(0)?;
                } else {
                    for id in ids {
                        let metadata = self.store.get_metadata(id).map_err(|error| {
                            crate::storage_errors::storage_error(
                                "scan maintenance relation",
                                &error,
                            )
                        })?;
                        if let Some(location) =
                            metadata.and_then(uqa_storage::DocumentMetadata::tuple_location)
                        {
                            visited.visit(location.block())?;
                        }
                    }
                }
                if visited.count != previous {
                    sample.observer.visited_blocks(visited.count);
                }
            }
        }
        cancellation.check()?;
        control.check()?;
        if let Some(sample) = &self.sample {
            sample.observer.end_relation(sample.child, sample.blocks);
        }
        Ok(())
    }
}
