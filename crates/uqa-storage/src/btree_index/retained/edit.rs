//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered changes stage a private path. Only a checked root swap can expose it.

use super::{
    records::{invalid, Node, Records, MAX_HEIGHT},
    tree, RetainedValueIndex,
};
use crate::{
    mvcc::{PrivateRecordReadScope, PrivateRecordRevision},
    read_control::StorageReadControl,
    StorageBackendResult,
};
use std::{cmp::Ordering, sync::Arc};
use uqa_core::{
    memory::{Budgeted, BudgetedVec},
    DocId, Value,
};

/// The caller supplies all ordering decisions. The Core-ordered entry points on
/// the underlying tree are inaccessible through this handle.
#[derive(Clone)]
pub struct ComparisonIndex {
    pub(super) values: RetainedValueIndex,
    lineage: Arc<Lineage>,
}

// Forks share one identity even when they have no records or share an allowance.
struct Lineage;

impl ComparisonIndex {
    #[must_use]
    pub fn new(bytes: usize) -> Self {
        Self {
            values: RetainedValueIndex::new(bytes),
            lineage: Arc::new(Lineage),
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Fork the current records before yielding a comparison. The resulting
    /// operation borrows the evaluated key, leaving the index free for writers.
    pub fn edit<'a>(
        &self,
        id: DocId,
        value: Option<&'a Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<OrderedEdit<'a>> {
        OrderedEdit::start(&self.values, id, value, control, Some(&self.lineage))
    }

    /// Read by identity, preserving the allowance for the decoded value.
    pub fn get(
        &self,
        id: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<Budgeted<Value>>> {
        let records = self.values.records_for(control);
        records.read.get_owned(&records.snapshot()?, id)
    }

    /// Capture evaluated entries in identity order for backup or a rebuild.
    pub fn capture(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Budgeted<super::RetainedValueIndexSnapshot>> {
        self.values.capture(control)
    }
}

/// Both inputs remain valid until the reply consumes the owning operation.
/// Compare the search key to the stored key, excluding the row identity.
pub struct KeyComparison<'a> {
    pub search: &'a Value,
    pub stored: &'a Value,
}

struct PathEntry {
    id: DocId,
    node: Node,
    left: bool,
}

struct Pivot {
    id: DocId,
    node: Node,
    value: Budgeted<Value>,
}

/// An unpublished removal followed by an optional insertion on the same fork.
/// The path holds only node headers. At most one pivot and one old key are decoded.
#[must_use]
pub struct OrderedEdit<'a> {
    next: RetainedValueIndex,
    basis: Option<PrivateRecordRevision>,
    change: EvaluatedChange<'a>,
    old: Option<Budgeted<Value>>,
    pivot: Option<Pivot>,
    path: BudgetedVec<PathEntry>,
    // Decoded spill blocks are cached for this search. No lock or cursor is held.
    _reads: PrivateRecordReadScope,
}

/// Inputs retained across a structural conflict. The first value chunk changes
/// with the value, whereas rotations can rewrite the node of an unchanged row.
#[must_use]
pub struct EvaluatedChange<'a> {
    id: DocId,
    value: Option<&'a Value>,
    target: Option<EditTarget>,
    control: StorageReadControl,
}

struct EditTarget {
    lineage: Arc<Lineage>,
    prior: Option<PrivateRecordRevision>,
}

impl<'a> EvaluatedChange<'a> {
    fn target(&self, index: &ComparisonIndex) -> StorageBackendResult<&EditTarget> {
        self.control.check()?;
        self.target
            .as_ref()
            .filter(|target| Arc::ptr_eq(&target.lineage, &index.lineage))
            .ok_or_else(|| invalid("different ordered index"))
    }

    /// Reuse the evaluated inputs when other rows changed. A changed target
    /// returns None so the transaction owner can resolve the row conflict.
    pub fn retry(self, index: &ComparisonIndex) -> StorageBackendResult<Option<OrderedEdit<'a>>> {
        let prior = self.target(index)?.prior;
        let records = index.values.records_for(&self.control);
        if records.key_revision(&records.snapshot()?, self.id)? != prior {
            return Ok(None);
        }
        index.edit(self.id, self.value, &self.control).map(Some)
    }
}

/// A complete candidate root and the revision against which its path was selected.
#[must_use]
pub struct IndexRecipe<'a> {
    next: RetainedValueIndex,
    basis: Option<PrivateRecordRevision>,
    change: EvaluatedChange<'a>,
}

#[must_use]
pub enum IndexPublication<'a> {
    Applied,
    Stale(EvaluatedChange<'a>),
}

impl<'a> IndexRecipe<'a> {
    /// No comparison, value decoding or structural rework occurs at publication.
    pub fn publish(
        self,
        index: &mut ComparisonIndex,
    ) -> StorageBackendResult<IndexPublication<'a>> {
        self.change.target(index)?;
        if index.values.records.current_revision() != self.basis {
            return Ok(IndexPublication::Stale(self.change));
        }
        index.values = self.next;
        Ok(IndexPublication::Applied)
    }
}

impl<'a> OrderedEdit<'a> {
    fn start(
        index: &RetainedValueIndex,
        id: DocId,
        value: Option<&'a Value>,
        control: &StorageReadControl,
        lineage: Option<&Arc<Lineage>>,
    ) -> StorageBackendResult<Self> {
        control.check()?;
        let next = index.clone();
        let records = next.records_for(control);
        let reads = records.read_scope()?;
        let snapshot = records.snapshot()?;
        let old = records.read.get_owned(&snapshot, id)?;
        let change = EvaluatedChange {
            id,
            value,
            target: match lineage {
                Some(lineage) => Some(EditTarget {
                    lineage: Arc::clone(lineage),
                    prior: records.key_revision(&snapshot, id)?,
                }),
                None => None,
            },
            control: control.clone(),
        };
        let mut edit = Self {
            basis: snapshot.revision(),
            next,
            old,
            pivot: None,
            path: BudgetedVec::new(change.control.memory()),
            change,
            _reads: reads,
        };
        drop(snapshot);
        if edit.old.is_some() || edit.change.value.is_some() {
            edit.descend(index.root)?;
        }
        Ok(edit)
    }

    /// A missing comparison means the structural recipe is complete.
    #[must_use]
    pub fn comparison(&self) -> Option<KeyComparison<'_>> {
        let pivot = self.pivot.as_ref()?;
        Some(KeyComparison {
            search: self
                .old
                .as_deref()
                .or(self.change.value)
                .expect("active search key"),
            stored: &pivot.value,
        })
    }

    /// A reply consumes its exact request, including on cancellation or failure.
    pub fn answer(mut self, ordering: Ordering) -> StorageBackendResult<Self> {
        self.change.control.check()?;
        let pivot = self
            .pivot
            .take()
            .ok_or_else(|| invalid("ordered edit is complete"))?;
        drop(pivot.value);
        let order = ordering.then_with(|| self.change.id.cmp(&pivot.id));
        let left = order.is_lt();
        self.path.push(PathEntry {
            id: pivot.id,
            node: pivot.node,
            left,
        })?;
        self.descend(if left {
            pivot.node.left
        } else {
            pivot.node.right
        })?;
        Ok(self)
    }

    fn remove_previous(&mut self, node: Node) -> StorageBackendResult<()> {
        if self.old.take().is_none() {
            return Err(invalid("duplicate ordered identity"));
        }
        let records = self.next.records_for(&self.change.control);
        let root = tree::detach(&records, node, self.path.len())?;
        self.rebuild(root)?;
        self.next
            .records_for(&self.change.control)
            .remove_value(self.change.id)?;
        self.next.len = self
            .next
            .len
            .checked_sub(1)
            .ok_or_else(|| invalid("empty deletion path"))?;
        if self.change.value.is_some() {
            self.descend(self.next.root)?;
        }
        Ok(())
    }

    fn descend(&mut self, current: Option<DocId>) -> StorageBackendResult<()> {
        self.change.control.check()?;
        if self.path.len() >= usize::from(MAX_HEIGHT) {
            return Err(invalid("ordered path exceeds the maximum AVL height"));
        }
        let records = self.next.records_for(&self.change.control);
        if let Some(id) = current {
            let snapshot = records.snapshot()?;
            let node = records.node(id)?;
            // The identity locates the exact prior tuple. Deleting it does
            // not require comparing that tuple to itself.
            if self.change.id == id {
                drop(snapshot);
                return self.remove_previous(node);
            }
            self.pivot = Some(Pivot {
                id,
                node,
                value: records.read.value(&snapshot, id, node.bytes)?,
            });
            return Ok(());
        }
        if self.old.is_some() {
            return Err(invalid("missing deletion path"));
        }
        let id = self.change.id;
        records.put_value(id, self.change.value.expect("insertion key"))?;
        self.rebuild(Some(id))?;
        self.next.len = self
            .next
            .len
            .checked_add(1)
            .ok_or_else(|| invalid("row count overflow"))?;
        Ok(())
    }

    fn rebuild(&mut self, mut child: Option<DocId>) -> StorageBackendResult<()> {
        let records = self.next.records_for(&self.change.control);
        while let Some(mut entry) = self.path.pop() {
            self.change.control.check()?;
            if entry.left {
                entry.node.left = child;
            } else {
                entry.node.right = child;
            }
            child = Some(tree::balance(&records, entry.id, entry.node)?);
        }
        self.next.root = child;
        Ok(())
    }

    pub fn finish(self) -> StorageBackendResult<IndexRecipe<'a>> {
        self.change.control.check()?;
        if self.pivot.is_some() {
            return Err(invalid("ordered edit needs a comparison"));
        }
        Ok(IndexRecipe {
            next: self.next,
            basis: self.basis,
            change: self.change,
        })
    }
}

impl RetainedValueIndex {
    pub(super) fn records_for(&self, control: &StorageReadControl) -> Records<'_> {
        Records::new(&self.records, &self.memory, control)
    }

    pub(super) fn replace_core(
        &mut self,
        id: DocId,
        value: Option<&Value>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        let mut edit = OrderedEdit::start(self, id, value, control, None)?;
        while let Some(keys) = edit.comparison() {
            let order = keys.search.cmp(keys.stored);
            edit = edit.answer(order)?;
        }
        *self = edit.finish()?.next;
        Ok(())
    }
}
