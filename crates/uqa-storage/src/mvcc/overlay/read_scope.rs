//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Explicit point-read lifetimes share decoded immutable blocks without changing record visibility.

use uqa_core::memory::BudgetedVec;

use crate::mvcc::VersionResult;
use crate::read_control::StorageReadControl;

use super::{run::RunCacheReader, run_set::RunSet, PrivateRecordSnapshot};

/// Keeps the existing run caches active across related point lookups. Cached bytes remain charged to their owning allowance; the last reader releases them even if an immutable snapshot or savepoint still retains the run. This scope owns no record view and does not pin returned values.
pub struct PrivateRecordReadScope {
    readers: BudgetedVec<RunCacheReader>,
}

impl PrivateRecordReadScope {
    /// Start a bounded read over one or more immutable private views. Each source adds its run readers to the same lifetime.
    pub fn new(control: &StorageReadControl) -> Self {
        Self {
            readers: BudgetedVec::new(control.memory()),
        }
    }

    pub(super) fn from_runs(runs: &RunSet, control: &StorageReadControl) -> VersionResult<Self> {
        let mut scope = Self::new(control);
        scope.include_runs(runs, control)?;
        Ok(scope)
    }

    fn include_runs(&mut self, runs: &RunSet, control: &StorageReadControl) -> VersionResult<()> {
        control.check()?;
        for run in runs.newest_first() {
            self.readers.push(run.cache_reader())?;
        }
        Ok(())
    }
}

impl PrivateRecordSnapshot {
    /// Share decoded blocks across point reads of this immutable view. Retaining the view alone does not retain decoded blocks; dropping the last active scope releases them. Existing read methods retain their cancellation and allowance checks.
    pub fn read_scope(
        &self,
        control: &StorageReadControl,
    ) -> VersionResult<PrivateRecordReadScope> {
        PrivateRecordReadScope::from_runs(&self.runs, control)
    }

    /// Retain this view's run blocks alongside those of other layers read by the same operation.
    pub fn retain_point_reads(
        &self,
        scope: &mut PrivateRecordReadScope,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        scope.include_runs(&self.runs, control)
    }
}

#[cfg(test)]
mod tests;
