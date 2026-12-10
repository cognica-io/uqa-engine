//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan one retained relation for maintenance and report its distinct logical tuple blocks.

use std::sync::Arc;
use uqa_core::{CancellationToken, DocId};
use uqa_sql::SQLError;
use uqa_storage::DocumentStore;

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

impl RelationScan<'_> {
    /// Count live rows in the same retained view that supplies the block observations.
    pub fn count_rows(
        &self,
        reads: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<u64, SQLError> {
        let mut count = 0_u64;
        self.visit_id_batches(
            ROW_BATCH,
            reads.cancellation(),
            reads.production_control(),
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
        mut visit: impl FnMut(&[DocId]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut visited = uqa_core::memory::ProductionMap::new(control);
        if let Some(sample) = &self.sample {
            sample.observer.begin_relation(sample.child, sample.blocks);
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
            let first_batch = after.is_none();
            after = Some(*last);
            visit(&ids)?;
            if let Some(sample) = self
                .sample
                .as_ref()
                .filter(|sample| first_batch && sample.blocks == 1)
            {
                sample.observer.visited_blocks(1);
            }
            if let Some(sample) = self.sample.as_ref().filter(|sample| sample.blocks > 1) {
                let previous = visited.len();
                for id in ids {
                    if let Some(location) = self
                        .store
                        .get_metadata(id)
                        .map_err(|error| {
                            crate::storage_errors::storage_error(
                                "scan maintenance relation",
                                &error,
                            )
                        })?
                        .and_then(uqa_storage::DocumentMetadata::tuple_location)
                    {
                        if visited.get(&location.block()).is_none() {
                            visited.insert_copy(location.block(), ())?;
                        }
                    }
                }
                if visited.len() != previous {
                    sample
                        .observer
                        .visited_blocks(i64::try_from(visited.len()).map_err(|_| {
                            SQLError::Internal("maintenance block count exceeds bigint".into())
                        })?);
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
