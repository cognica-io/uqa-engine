//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact retained value lookup with bounded resident state and independent writable snapshots.

use crate::{mvcc::PrivateRecordChanges, read_control::StorageReadControl, StorageBackendResult};
use std::ops::Bound;
use uqa_core::{
    memory::{Budgeted, MemoryBudget},
    DocId, Value,
};

mod capture;
mod edit;
pub use edit::{
    ComparisonIndex, EvaluatedChange, IndexPublication, IndexRecipe, KeyComparison, OrderedEdit,
};
mod range;
pub use range::{OrderedRows, RangeSearch};
mod records;
mod tree;
pub use capture::RetainedValueIndexSnapshot;
use records::Records;

/// A physical value index whose ordered nodes and value chunks use the existing encrypted private-record runs. Core ordering is unchanged; SQL operator selection belongs to the caller. Each replacement publishes a new root only after all of its writes succeed. Cloning shares immutable runs and forks subsequent updates.
pub struct RetainedValueIndex {
    records: PrivateRecordChanges,
    memory: MemoryBudget,
    tier_bytes: usize,
    root: Option<DocId>,
    len: usize,
}

impl Clone for RetainedValueIndex {
    fn clone(&self) -> Self {
        Self {
            records: self.records.fork(),
            memory: self.memory.clone(),
            tier_bytes: self.tier_bytes,
            root: self.root,
            len: self.len,
        }
    }
}

impl RetainedValueIndex {
    /// One fixed 64KiB workspace remains available for run metadata and encrypted I/O when the caller chooses an earlier spill threshold. An indivisible decoded value is separate from retained state.
    pub fn new(bytes: usize) -> Self {
        let memory = MemoryBudget::new(bytes.max(64 * 1024));
        Self {
            records: PrivateRecordChanges::with_memory_tier_limit(&memory, bytes / 4),
            memory,
            tier_bytes: bytes / 4,
            root: None,
            len: 0,
        }
    }

    /// Build a balanced tree in one ordered pass. The source has already completed capture and sorting; this constructor invokes no SQL operation. Invalid order, duplicate identities or a mismatched count publish no owner.
    pub fn from_ordered(
        bytes: usize,
        count: usize,
        source: &mut dyn FnMut() -> StorageBackendResult<Option<(DocId, Value)>>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mut index = Self::new(bytes);
        let records = Records::new(&index.records, &index.memory, control);
        let mut builder = tree::Builder {
            records: &records,
            source,
            previous: None,
        };
        index.root = builder.build(count, 0)?.0;
        if (builder.source)()?.is_some() {
            return Err(records::invalid("long ordered index input"));
        }
        index.len = count;
        Ok(index)
    }

    /// An exact range count uses subtree ranks and does not visit every matching key.
    pub fn count_range(
        &self,
        low: Bound<&Value>,
        high: Bound<&Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<usize> {
        Ok(self.core_range(low, high, control)?.remaining())
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.records = PrivateRecordChanges::with_memory_tier_limit(&self.memory, self.tier_bytes);
        self.root = None;
        self.len = 0;
    }

    pub fn contains(&self, id: DocId, control: &StorageReadControl) -> StorageBackendResult<bool> {
        let records = Records::new(&self.records, &self.memory, control);
        records.current_node(id).map(|node| node.is_some())
    }

    /// Read the original representation, without SQL interpretation or reevaluation.
    pub fn get(
        &self,
        id: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<Value>> {
        let records = Records::new(&self.records, &self.memory, control);
        let _scope = records.read_scope()?;
        let snapshot = records.snapshot()?;
        Ok(records
            .read
            .get_owned(&snapshot, id)?
            .map(|value| value.into_parts().0))
    }

    /// Insert, replace or delete one identity atomically. A failed spill, encoding or cancellation leaves this index and every earlier clone unchanged.
    pub fn replace(
        &mut self,
        id: DocId,
        value: Option<&Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        self.replace_core(id, value, control)
    }

    /// Visit an exact Core value interval in value/identity order. Equal values therefore yield distinct ascending identities without sorting or copying the complete bucket.
    pub fn visit_range(
        &self,
        low: Bound<&Value>,
        high: Bound<&Value>,
        control: &StorageReadControl,
        visit: &mut dyn FnMut(DocId) -> StorageBackendResult<bool>,
    ) -> StorageBackendResult<()> {
        for id in self.core_range(low, high, control)? {
            if !visit(id?)? {
                break;
            }
        }
        Ok(())
    }

    /// Physical identities are traversed independently of value order, preserving a caller's fallible SQL comparison order.
    pub fn visit_values(
        &self,
        control: &StorageReadControl,
        visit: &mut dyn FnMut(DocId, Value) -> StorageBackendResult<bool>,
    ) -> StorageBackendResult<()> {
        let records = Records::new(&self.records, &self.memory, control);
        let _scope = records.read_scope()?;
        let snapshot = records.snapshot()?;
        records.visit_values(&snapshot, visit)
    }

    /// Transfer each decoded value together with its original invoking allowance. Private-run workspace keeps the index's separate fixed budget; decoded payloads never escape the caller's admission.
    pub fn visit_values_owned(
        &self,
        control: &StorageReadControl,
        visit: &mut dyn FnMut(DocId, Budgeted<Value>) -> StorageBackendResult<bool>,
    ) -> StorageBackendResult<()> {
        let records = Records::new(&self.records, &self.memory, control);
        let _scope = records.read_scope()?;
        let snapshot = records.snapshot()?;
        records.visit_values_owned(&snapshot, visit)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod comparison_tests;
