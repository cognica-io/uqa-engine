//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An indexed heap can release dead line pointers after every index has completed its bulk deletion.

use super::{
    visibility::TupleVisibility, IndexCleanup, Phase, PhysicalIndexDefinitions,
    StorageBackendError, StorageBackendResult, StorageReadControl, VacuumHeap, VacuumProgress,
};
use crate::maintenance::scan::HeapBlockVisits;
use uqa_core::{
    memory::{BudgetedVec, MemoryError},
    TupleLocation,
};
use uqa_storage::mvcc::{HeapPrune, TupleVersionDirectory, TupleVersionRecord};

/// `PostgreSQL` truncates its two-percent page threshold to a whole block before comparing the dead-page count.
const BYPASS_PAGE_DIVISOR: i64 = 50;
const BYPASS_MAX_BYTES: usize = 32 * 1024 * 1024;

pub(super) struct DeadItems<'a, 'heap> {
    heap: &'a VacuumHeap<'heap>,
    directory: &'a dyn TupleVersionDirectory,
    indexes: &'a PhysicalIndexDefinitions,
    policy: IndexCleanup,
    progress: Option<&'a dyn VacuumProgress>,
    reads: &'a StorageReadControl,
    locations: BudgetedVec<TupleLocation>,
    pages: i64,
    indexed: bool,
    completed_cycle: bool,
    current_rows: u64,
    not_visible: HeapBlockVisits<'a>,
}

impl<'a, 'heap> DeadItems<'a, 'heap> {
    pub(super) fn new(
        heap: &'a VacuumHeap<'heap>,
        directory: &'a dyn TupleVersionDirectory,
        indexes: &'a PhysicalIndexDefinitions,
        policy: IndexCleanup,
        progress: Option<&'a dyn VacuumProgress>,
        reads: &'a StorageReadControl,
    ) -> Self {
        Self {
            heap,
            directory,
            indexes,
            policy,
            progress,
            reads,
            locations: BudgetedVec::new(reads.memory()),
            pages: 0,
            indexed: indexes.local_indexes(heap.name).next().is_some(),
            completed_cycle: false,
            current_rows: 0,
            not_visible: HeapBlockVisits::new(heap.blocks, reads.production_control()),
        }
    }

    pub(super) fn visit(
        &mut self,
        page: &[(TupleLocation, TupleVersionRecord)],
    ) -> StorageBackendResult<()> {
        let mut added = false;
        for &(location, record) in page {
            self.reads.check()?;
            if record != TupleVersionRecord::Dead {
                let Some(visibility) = self.heap.visibility else {
                    continue;
                };
                match visibility.classify(location, record, self.reads)? {
                    TupleVisibility::Current { visible_to_all } => {
                        self.current_rows += 1;
                        if !visible_to_all {
                            self.not_visible.observe_position(Some(location))?;
                        }
                        continue;
                    }
                    TupleVisibility::Retained => {
                        self.not_visible.observe_position(Some(location))?;
                        continue;
                    }
                    TupleVisibility::Removable => {}
                }
                if self.indexed
                    && !self.directory.prune_record(
                        self.heap.namespace,
                        location,
                        record,
                        HeapPrune::MarkDead,
                        self.reads,
                    )?
                {
                    self.not_visible.observe_position(Some(location))?;
                    continue;
                }
            }
            if !self.indexed {
                self.free(location, record)?;
                continue;
            }
            match self.locations.reserve(1) {
                Err(MemoryError::Limit { .. }) if !self.locations.is_empty() => {
                    self.report_items()?;
                    self.cycle(true)?;
                    if let Some(progress) = self.progress {
                        progress.phase(Phase::ScanHeap, 0);
                    }
                }
                result => result?,
            }
            if self
                .locations
                .last()
                .is_none_or(|previous| previous.block() != location.block())
            {
                self.pages += 1;
            }
            self.locations.push(location)?;
            added = true;
        }
        if added {
            self.report_items()?;
        }
        Ok(())
    }

    fn report_items(&self) -> StorageBackendResult<()> {
        if let Some(progress) = self.progress {
            let count = i64::try_from(self.locations.len()).map_err(|error| {
                uqa_storage::StorageBackendError::backend("VACUUM dead item count", error)
            })?;
            let bytes = i64::try_from(self.bytes()).map_err(|error| {
                uqa_storage::StorageBackendError::backend("VACUUM dead item memory", error)
            })?;
            progress.dead_items(count, bytes);
        }
        Ok(())
    }

    fn bytes(&self) -> usize {
        self.locations.capacity() * size_of::<TupleLocation>()
    }

    pub(super) fn finish(mut self, rows: u64) -> StorageBackendResult<(bool, u32)> {
        self.cycle(false)?;
        // Rows without installed origins carry no proof of visibility.
        let visible = if self.heap.visibility.is_some() && self.current_rows == rows {
            u32::try_from(self.not_visible.remaining())
                .map_err(|error| StorageBackendError::backend("VACUUM all-visible blocks", error))?
        } else {
            0
        };
        Ok((self.completed_cycle, visible))
    }

    fn free(
        &mut self,
        location: TupleLocation,
        record: TupleVersionRecord,
    ) -> StorageBackendResult<()> {
        if !self.directory.prune_record(
            self.heap.namespace,
            location,
            record,
            HeapPrune::Free,
            self.reads,
        )? {
            self.not_visible.observe_position(Some(location))?;
        }
        Ok(())
    }

    fn cycle(&mut self, full: bool) -> StorageBackendResult<()> {
        if self.locations.is_empty() {
            return Ok(());
        }
        let bypass = self.policy == IndexCleanup::Auto
            && !full
            && !self.completed_cycle
            && self.pages < self.heap.blocks / BYPASS_PAGE_DIVISOR
            && self.bytes() < BYPASS_MAX_BYTES;
        if self.policy != IndexCleanup::Off && !bypass {
            self.heap.visit_indexes(
                self.indexes,
                Phase::VacuumIndexes,
                false,
                self.progress,
                self.reads,
            )?;
            self.completed_cycle = true;
            if let Some(progress) = self.progress {
                progress.index_vacuum_finished();
                progress.phase(Phase::VacuumHeap, 0);
            }
            let mut previous_block = None;
            for index in 0..self.locations.len() {
                let location = self.locations[index];
                self.reads.check()?;
                if previous_block != Some(location.block()) {
                    previous_block = Some(location.block());
                    if let Some(progress) = self.progress {
                        progress.vacuuming_block(location.block());
                    }
                }
                self.free(location, TupleVersionRecord::Dead)?;
            }
        } else {
            // A skipped index pass leaves LP_DEAD entries on their blocks.
            for &location in self.locations.iter() {
                self.reads.check()?;
                self.not_visible.observe_position(Some(location))?;
            }
        }
        self.locations = BudgetedVec::new(self.reads.memory());
        self.pages = 0;
        Ok(())
    }
}
