//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! An indexed heap can release dead line pointers after every index has completed its bulk deletion.

use super::{
    IndexCleanup, Phase, PhysicalIndexDefinitions, StorageBackendResult, StorageReadControl,
    VacuumHeap, VacuumProgress,
};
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
                if !visibility.aborted_installation(location, record, self.reads)? {
                    continue;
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
                    continue;
                }
            }
            if !self.indexed {
                self.directory.prune_record(
                    self.heap.namespace,
                    location,
                    record,
                    HeapPrune::Free,
                    self.reads,
                )?;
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

    pub(super) fn finish(mut self) -> StorageBackendResult<bool> {
        self.cycle(false)?;
        Ok(self.completed_cycle)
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
            for &location in self.locations.iter() {
                self.reads.check()?;
                if previous_block != Some(location.block()) {
                    previous_block = Some(location.block());
                    if let Some(progress) = self.progress {
                        progress.vacuuming_block(location.block());
                    }
                }
                self.directory.prune_record(
                    self.heap.namespace,
                    location,
                    TupleVersionRecord::Dead,
                    HeapPrune::Free,
                    self.reads,
                )?;
            }
        }
        self.locations = BudgetedVec::new(self.reads.memory());
        self.pages = 0;
        Ok(())
    }
}
