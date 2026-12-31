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
    mvcc::{TupleVersionRecord, TupleVersionScan},
    read_control::StorageReadControl,
    DocumentStore, StorageBackendResult, TupleLocation,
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
pub(crate) struct HeapBlockVisits<'a> {
    total: i64,
    count: i64,
    seen: ProductionMap<'a, u32, ()>,
}

impl<'a> HeapBlockVisits<'a> {
    pub(crate) fn new(total: i64, control: ProductionControl<'a>) -> Self {
        Self {
            total,
            count: 0,
            seen: ProductionMap::new(control),
        }
    }

    /// Include the blocks occupied by the selected visible documents in this relation's physical scan.
    pub(crate) fn observe(
        &mut self,
        ids: &[DocId],
        mut location: impl FnMut(DocId) -> StorageBackendResult<Option<TupleLocation>>,
    ) -> StorageBackendResult<Option<i64>> {
        let previous = self.count;
        for &id in ids {
            if self.complete() {
                break;
            }
            let position = if self.needs_position() {
                location(id)?
            } else {
                None
            };
            self.observe_position(position)?;
        }
        Ok((self.count != previous).then_some(self.count))
    }

    pub(super) fn remaining(&self) -> i64 {
        self.total - self.count
    }

    pub(super) fn complete(&self) -> bool {
        self.count >= self.total
    }

    pub(super) fn needs_position(&self) -> bool {
        self.total > 1 && !self.complete()
    }

    /// A selected position already read for tuple ordering can also supply progress.
    pub(super) fn observe_position(
        &mut self,
        position: Option<TupleLocation>,
    ) -> Result<Option<i64>, ValueRetentionError> {
        let previous = self.count;
        if self.total == 1 {
            self.visit(0)?;
        } else if let Some(location) = position {
            self.visit(location.block())?;
        }
        Ok((self.count != previous).then_some(self.count))
    }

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

pub(super) type HeapBatch<'a> =
    dyn FnMut(&[(TupleLocation, TupleVersionRecord)]) -> StorageBackendResult<()> + 'a;

struct PhysicalScan<'a> {
    cursor: Box<dyn TupleVersionScan>,
    reads: &'a StorageReadControl,
    consume: Option<&'a mut HeapBatch<'a>>,
}

/// Read the visible heap version rather than an index root from an earlier update.
pub(super) fn heap_location(
    store: &dyn DocumentStore,
    id: DocId,
) -> Result<Option<TupleLocation>, SQLError> {
    store
        .visible_tuple_location(id, uqa_storage::document_store::TupleScan::Heap)
        .map_err(|error| {
            crate::storage_errors::storage_error("read maintenance tuple position", &error)
        })
}

impl RelationScan<'_> {
    /// Count visible documents and include occupied physical blocks when reporting the heap scan.
    pub(super) fn count_heap_rows<'a>(
        &self,
        reads: &'a StorageReadControl,
        versions: Option<Box<dyn TupleVersionScan>>,
        consume: Option<&'a mut HeapBatch<'a>>,
    ) -> Result<u64, SQLError> {
        let mut count = 0_u64;
        self.visit_batches(
            ROW_BATCH,
            reads.cancellation(),
            reads.production_control(),
            versions.map(|cursor| PhysicalScan {
                cursor,
                reads,
                consume,
            }),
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

    /// A statistic's sample order follows visible tuple locations after
    /// replacement writes, including HOT chains. The ordered runs spill.
    pub(super) fn visit_heap_batches(
        &self,
        bytes: usize,
        cancellation: &CancellationToken,
        control: ProductionControl<'_>,
        mut visit: impl FnMut(&[DocId]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        if self.store.ids_follow_tuple_order() {
            return self.visit_id_batches(ROW_BATCH, cancellation, control, visit);
        }
        let mut positions = crate::mutation::HeapPositions::new(bytes, cancellation.clone());
        self.visit_id_batches(ROW_BATCH, cancellation, control, |ids| {
            for &id in ids {
                control.check()?;
                let location = heap_location(self.store.as_ref(), id)?;
                positions.insert(id, location)?;
            }
            Ok(())
        })?;
        let mut ids = [0; ROW_BATCH];
        let mut filled = 0;
        positions.visit(&mut |id| {
            ids[filled] = id;
            filled += 1;
            if filled == ROW_BATCH {
                visit(&ids)?;
                filled = 0;
            }
            Ok(())
        })?;
        if filled != 0 {
            visit(&ids[..filled])?;
        }
        Ok(())
    }

    fn visit_batches(
        &self,
        batch_size: usize,
        cancellation: &CancellationToken,
        control: ProductionControl<'_>,
        versions: Option<PhysicalScan<'_>>,
        mut visit: impl FnMut(&[DocId]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut visited = HeapBlockVisits::new(
            self.sample.as_ref().map_or(0, |sample| sample.blocks),
            control,
        );
        if let Some(sample) = &self.sample {
            sample.observer.begin_relation(sample.child, sample.blocks);
        }
        if let Some(PhysicalScan {
            mut cursor,
            reads,
            mut consume,
        }) = versions
        {
            let mut page = uqa_core::memory::BudgetedVec::new(reads.memory());
            let error =
                |error| crate::storage_errors::storage_error("scan installed heap tuples", &error);
            let limit =
                std::num::NonZeroUsize::new(ROW_BATCH).expect("a heap scan page contains rows");
            loop {
                let previous = visited.count;
                let more = cursor
                    .visit_next(limit, reads, &mut |location, record| {
                        visited.visit(location.block())?;
                        if consume.is_some() {
                            page.push((location, record))?;
                        }
                        Ok(true)
                    })
                    .map_err(error)?;
                if let Some(consume) = consume.as_mut() {
                    consume(&page).map_err(error)?;
                    page.clear();
                }
                if let Some(sample) = self.sample.as_ref().filter(|_| visited.count != previous) {
                    sample.observer.visited_blocks(visited.count);
                }
                if !more {
                    break;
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
            if let Some(sample) = &self.sample {
                let count = visited
                    .observe(&ids, |id| {
                        Ok(self
                            .store
                            .get_metadata(id)?
                            .and_then(uqa_storage::DocumentMetadata::tuple_location))
                    })
                    .map_err(|error| {
                        crate::storage_errors::storage_error("scan maintenance relation", &error)
                    })?;
                if let Some(count) = count {
                    sample.observer.visited_blocks(count);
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
