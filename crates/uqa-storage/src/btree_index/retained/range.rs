//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A rank search consults the comparator at most once per visited node and
//! endpoint. Cursor movement uses subtree sizes on the same immutable root.

use super::{
    records::{invalid, Node, ReadAccess, MAX_HEIGHT},
    ComparisonIndex, KeyComparison, RetainedValueIndex,
};
use crate::{
    mvcc::{PrivateRecordReadScope, PrivateRecordSnapshot},
    read_control::StorageReadControl,
    StorageBackendResult,
};
use std::{cmp::Ordering, ops::Bound};
use uqa_core::{
    memory::{Budgeted, BudgetedVec},
    DocId, Value,
};

struct RangeSnapshot {
    records: ReadAccess,
    snapshot: PrivateRecordSnapshot,
    _reads: PrivateRecordReadScope,
    root: Option<DocId>,
    len: u64,
}

impl RangeSnapshot {
    fn new(index: &RetainedValueIndex, control: &StorageReadControl) -> StorageBackendResult<Self> {
        control.check()?;
        let records = index.records_for(control);
        let snapshot = records.snapshot()?;
        let reads = records.read_scope()?;
        Ok(Self {
            records: records.read,
            snapshot,
            _reads: reads,
            root: index.root,
            len: index.len as u64,
        })
    }

    fn node(&self, id: DocId) -> StorageBackendResult<Node> {
        self.records
            .node_at(&self.snapshot, id)?
            .ok_or_else(|| invalid("missing range node"))
    }

    fn count(&self, id: Option<DocId>) -> StorageBackendResult<u64> {
        id.map_or(Ok(0), |id| Ok(self.node(id)?.count))
    }
}

struct Endpoint<'a> {
    key: &'a Value,
    include_equal: bool,
}

impl<'a> Endpoint<'a> {
    fn prefix(bound: Bound<&'a Value>, upper: bool) -> Option<Self> {
        match bound {
            Bound::Unbounded => None,
            Bound::Included(key) => Some(Self {
                key,
                include_equal: upper,
            }),
            Bound::Excluded(key) => Some(Self {
                key,
                include_equal: !upper,
            }),
        }
    }
}

struct Rank<'a> {
    endpoint: Endpoint<'a>,
    node: Node,
    pivot: Budgeted<Value>,
    depth: u8,
    count: u64,
}

/// Both ranks and the resulting cursor refer to one view, even if another
/// writer replaces the live root between two comparisons.
#[must_use]
pub struct RangeSearch<'a> {
    view: RangeSnapshot,
    pending: Option<Rank<'a>>,
    upper: Option<Endpoint<'a>>,
    start: Option<u64>,
    end: u64,
}

impl ComparisonIndex {
    pub fn range<'a>(
        &self,
        low: Bound<&'a Value>,
        high: Bound<&'a Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<RangeSearch<'a>> {
        RangeSearch::new(&self.values, low, high, control)
    }
}

impl<'a> RangeSearch<'a> {
    fn new(
        index: &RetainedValueIndex,
        low: Bound<&'a Value>,
        high: Bound<&'a Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let view = RangeSnapshot::new(index, control)?;
        let mut range = Self {
            end: view.len,
            view,
            pending: None,
            upper: Endpoint::prefix(high, true),
            start: None,
        };
        if let Some(lower) = Endpoint::prefix(low, false) {
            range.seek(lower, range.view.root, 0, 0)?;
        } else {
            range.begin_upper(0)?;
        }
        Ok(range)
    }

    fn begin_upper(&mut self, start: u64) -> StorageBackendResult<()> {
        self.start = Some(start);
        if let Some(upper) = self.upper.take() {
            self.seek(upper, self.view.root, 0, 0)?;
        }
        Ok(())
    }

    fn seek(
        &mut self,
        endpoint: Endpoint<'a>,
        next: Option<DocId>,
        count: u64,
        depth: u8,
    ) -> StorageBackendResult<()> {
        self.view.records.control.check()?;
        if let Some(id) = next {
            if depth >= MAX_HEIGHT {
                return Err(invalid("ordered path exceeds the maximum AVL height"));
            }
            let node = self.view.node(id)?;
            let pivot = self
                .view
                .records
                .value(&self.view.snapshot, id, node.bytes)?;
            self.pending = Some(Rank {
                endpoint,
                node,
                pivot,
                depth,
                count,
            });
        } else if self.start.is_none() {
            self.begin_upper(count)?;
        } else {
            self.end = count;
        }
        Ok(())
    }

    #[must_use]
    pub fn comparison(&self) -> Option<KeyComparison<'_>> {
        let rank = self.pending.as_ref()?;
        Some(KeyComparison {
            search: rank.endpoint.key,
            stored: &rank.pivot,
        })
    }

    pub fn answer(mut self, ordering: Ordering) -> StorageBackendResult<Self> {
        let rank = self
            .pending
            .take()
            .ok_or_else(|| invalid("range search is complete"))?;
        drop(rank.pivot);
        let mut count = rank.count;
        let next = if ordering.is_gt() || (ordering.is_eq() && rank.endpoint.include_equal) {
            count = count
                .checked_add(self.view.count(rank.node.left)?)
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| invalid("rank count overflow"))?;
            rank.node.right
        } else {
            rank.node.left
        };
        self.seek(rank.endpoint, next, count, rank.depth + 1)?;
        Ok(self)
    }

    /// A count needs no cursor movement or additional value decoding.
    pub fn finish(self) -> StorageBackendResult<OrderedRows> {
        self.view.records.control.check()?;
        let start = self
            .start
            .filter(|_| self.pending.is_none())
            .ok_or_else(|| invalid("range search needs a comparison"))?;
        if start > self.view.len || self.end > self.view.len {
            return Err(invalid("rank exceeds ordered population"));
        }
        let remaining = usize::try_from(self.end.saturating_sub(start))
            .map_err(|_| invalid("range count outside address space"))?;
        Ok(OrderedRows {
            pending: self.view.root,
            skip: start,
            descending: false,
            stack: BudgetedVec::new(self.view.records.payload.memory()),
            view: self.view,
            remaining,
        })
    }
}

/// Identity order breaks ties between equivalent keys. A caller can stop
/// without loading the rest of a bucket, including spilled duplicate keys.
pub struct OrderedRows {
    view: RangeSnapshot,
    pending: Option<DocId>,
    skip: u64,
    descending: bool,
    stack: BudgetedVec<(DocId, Option<DocId>)>,
    remaining: usize,
}

impl OrderedRows {
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.remaining
    }

    pub fn value(&self, id: DocId) -> StorageBackendResult<Option<Budgeted<Value>>> {
        self.view.records.get_owned(&self.view.snapshot, id)
    }

    fn step(&mut self) -> StorageBackendResult<DocId> {
        self.view.records.control.check()?;
        let mut depth = 0;
        while let Some(id) = self.pending.take() {
            self.view.records.control.check()?;
            if depth >= MAX_HEIGHT || self.stack.len() >= usize::from(MAX_HEIGHT) {
                return Err(invalid("ordered path exceeds the maximum AVL height"));
            }
            depth += 1;
            let node = self.view.node(id)?;
            let (first, last) = if self.descending {
                (node.right, node.left)
            } else {
                (node.left, node.right)
            };
            if self.skip > 0 {
                let count = self.view.count(first)?;
                if self.skip > count {
                    self.skip -= count + 1;
                    self.pending = last;
                    continue;
                }
                if self.skip == count {
                    self.skip = 0;
                    self.pending = last;
                    return Ok(id);
                }
            }
            self.stack.push((id, last))?;
            self.pending = first;
        }
        let (id, right) = self
            .stack
            .pop()
            .ok_or_else(|| invalid("truncated ordered range"))?;
        self.pending = right;
        Ok(id)
    }
}

impl Iterator for OrderedRows {
    type Item = StorageBackendResult<DocId>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let result = self.step();
        self.remaining = if result.is_err() {
            0
        } else {
            self.remaining - 1
        };
        Some(result)
    }
}

impl RetainedValueIndex {
    /// Open an independent value/identity traversal at either end of a bounded range.
    pub fn ordered_range(
        &self,
        low: Bound<&Value>,
        high: Bound<&Value>,
        descending: bool,
        control: &StorageReadControl,
    ) -> StorageBackendResult<OrderedRows> {
        let mut rows = self.core_range(low, high, control)?;
        if descending {
            rows.descending = true;
            rows.skip = rows.view.len - rows.skip - rows.remaining as u64;
        }
        Ok(rows)
    }

    pub(super) fn core_range(
        &self,
        low: Bound<&Value>,
        high: Bound<&Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<OrderedRows> {
        let mut range = RangeSearch::new(self, low, high, control)?;
        while let Some(keys) = range.comparison() {
            let ordering = keys.search.cmp(keys.stored);
            range = range.answer(ordering)?;
        }
        range.finish()
    }
}
