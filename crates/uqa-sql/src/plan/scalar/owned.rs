//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Mutable scalar ownership follows constructor provenance instead of estimating a rewritten tree.

use super::{resources::Result, ScalarExpr};
use crate::schema::retention::CatalogRetentionError;
use uqa_core::{
    memory::{BudgetedVec, MemoryReservation, Produced, ProductionControl},
    Value,
};

mod call;
mod child_memory;
mod children;
use child_memory::ChildMemory;
pub(in crate::plan::scalar) use children::get_mut as child_slot_mut;
mod composite;
mod composites;
mod construction;
mod constructors;
mod edit;
mod folding;
pub(in crate::plan) use folding::Folding as ScalarMemoryFolding;
mod generated;
mod iteration;
mod literals;
mod metadata;
pub(in crate::plan::scalar) mod publication;
mod query_ids;
pub(crate) use query_ids::QueryIndexInput;
mod references;
mod replacement;
mod selection;
mod sequences;
mod traversal;
pub(in crate::plan) use sequences::Bind as SequenceBinding;
pub(crate) use traversal::{
    edit_statement_scalar, Edit as ScalarEdit, EditIdentity as ScalarEditIdentity,
};
pub(in crate::plan) mod windows;
pub use iteration::OwnedScalarChildren;
pub use replacement::ScalarNodeTransform;

/// A scalar expression whose child allocations can be transferred or discarded independently. The expression is read-only outside this owner's consuming operations; replacing raw IR through a mutable dereference would separate allocations from their reservations.
#[derive(Debug)]
pub struct OwnedScalarExpr {
    // Drop the complete expression before returning any of its allowances.
    pub(super) expression: ScalarExpr,
    pub(super) memory: Option<ScalarMemory>,
}

impl Drop for OwnedScalarExpr {
    fn drop(&mut self) {
        crate::ir::ownership::retire(&mut self.expression);
    }
}

/// Direct allocations include this node's names, types, values, child boxes and child-vector buffers. Each child's payload has its own owner; the metadata vector also admits its actual capacity before allocation.
#[derive(Debug)]
pub(crate) struct ScalarMemory {
    // The direct lease includes this metadata buffer; destroy it before releasing the lease.
    children: ChildMemory,
    pub(super) direct: MemoryReservation,
}

impl Drop for ScalarMemory {
    fn drop(&mut self) {
        if self.children.iter().all(Option::is_none) {
            return;
        }
        let empty = self.direct.budget().empty_reservation();
        let retained = Self {
            children: std::mem::take(&mut self.children),
            direct: std::mem::replace(&mut self.direct, empty),
        };
        drop(retained.into_reservation());
    }
}

impl ScalarMemory {
    pub(in crate::plan::scalar) fn new(direct: MemoryReservation) -> Self {
        Self {
            children: ChildMemory::default(),
            direct,
        }
    }

    pub(in crate::plan::scalar) fn from_parts(
        direct: MemoryReservation,
        mut children: Self,
    ) -> Self {
        children.direct.absorb(direct);
        children
    }

    fn into_parts(mut self) -> (MemoryReservation, BudgetedVec<Option<Self>>) {
        let children = self.children.take_buffer();
        let empty = self.direct.budget().empty_reservation();
        let mut direct = std::mem::replace(&mut self.direct, empty);
        let memory = direct.split(children.capacity() * size_of::<Option<Self>>());
        (direct, BudgetedVec::from_parts(children, memory))
    }

    fn child_buffer(&mut self) -> ScalarChildren<'_> {
        let children = self.children.take_buffer();
        let memory = self
            .direct
            .split(children.capacity() * size_of::<Option<Self>>());
        ScalarChildren {
            parent: self,
            buffer: Some(BudgetedVec::from_parts(children, memory)),
        }
    }

    pub(in crate::plan::scalar) fn reserve_children(
        &mut self,
        count: usize,
    ) -> std::result::Result<(), uqa_core::memory::MemoryError> {
        self.child_buffer()
            .buffer
            .as_mut()
            .expect("child buffer")
            .reserve(count)?;
        Ok(())
    }

    pub(in crate::plan::scalar) fn push_child(
        &mut self,
        child: Option<Self>,
    ) -> std::result::Result<(), uqa_core::memory::MemoryError> {
        let bytes = child.as_ref().map_or(0, Self::reserved_bytes);
        self.child_buffer()
            .buffer
            .as_mut()
            .expect("child buffer")
            .push(child)?;
        self.children.add_bytes(bytes);
        Ok(())
    }

    pub(crate) fn reserved_bytes(&self) -> usize {
        self.direct.bytes() + self.children.reserved_bytes()
    }

    pub(crate) fn into_reservation(self) -> MemoryReservation {
        let mut folding = folding::Folding::new(self);
        while !folding.advance() {}
        folding.finish()
    }
}

fn absorb_leaf(node: Option<ScalarMemory>, retained: &mut MemoryReservation) {
    if let Some(node) = node {
        let (direct, children) = node.into_parts();
        // All actual descendants were detached before the metadata buffer is released.
        debug_assert!(children.iter().all(Option::is_none));
        drop(children);
        retained.absorb(direct);
    }
}

/// Reattach metadata on success, rejection and unwinding before the parent can release its payloads.
struct ScalarChildren<'a> {
    parent: &'a mut ScalarMemory,
    buffer: Option<BudgetedVec<Option<ScalarMemory>>>,
}

impl Drop for ScalarChildren<'_> {
    fn drop(&mut self) {
        let (children, memory) = self.buffer.take().expect("child buffer").into_parts();
        self.parent.children.restore_buffer(children);
        self.parent.direct.absorb(memory);
    }
}

impl OwnedScalarExpr {
    pub(crate) fn into_rewrite_parts(mut self) -> (ScalarExpr, Option<ScalarMemory>) {
        (
            std::mem::replace(&mut self.expression, ScalarExpr::Star),
            self.memory.take(),
        )
    }

    pub(crate) fn from_rewrite_parts(expression: ScalarExpr, memory: Option<ScalarMemory>) -> Self {
        Self { expression, memory }
    }

    /// Move an ordinary scalar without claiming that its existing allocations were admitted. Controlled construction uses `ScalarExpr::copy_for_rewrite` instead.
    pub fn uncontrolled(expression: ScalarExpr) -> Self {
        Self {
            expression,
            memory: None,
        }
    }

    /// Construct a scalar leaf from a value whose producer already owns its payload allowance.
    pub fn literal(value: Produced<Value>, control: &ProductionControl<'_>) -> Result<Self> {
        let (value, memory) = value.into_parts();
        let output = Self {
            expression: ScalarExpr::Literal(value),
            memory: memory.map(ScalarMemory::new),
        };
        output.assert_owner(control);
        control.check()?;
        Ok(output)
    }

    pub fn reserved_bytes(&self) -> usize {
        self.memory.as_ref().map_or(0, ScalarMemory::reserved_bytes)
    }

    /// Rewrite a complete scalar owner. The callback may replace or select the root, but both its input and output must retain this production scope. Failure destroys all private inputs before returning.
    pub fn rewrite<E>(
        self,
        control: &ProductionControl<'_>,
        rewrite: impl FnOnce(Self) -> std::result::Result<Self, E>,
    ) -> std::result::Result<Self, E>
    where
        E: From<CatalogRetentionError>,
    {
        self.assert_owner(control);
        control.check().map_err(CatalogRetentionError::from)?;
        let output = rewrite(self)?;
        output.assert_owner(control);
        control.check().map_err(CatalogRetentionError::from)?;
        Ok(output)
    }

    /// Number of immediate scalar children, in copy order: call arguments, ordering keys and filter; window arguments, partition keys, ordering keys, frame bounds and filter; CASE base, condition/result pairs and ELSE.
    pub fn child_count(&self) -> usize {
        children::count(&self.expression)
    }

    /// Move one child out and destroy the parent and its other children. The child's former box or vector slot belongs to the discarded parent, so only the selected child's own allocations survive.
    pub fn select_child(mut self, index: usize) -> Self {
        let child = self.take_child(index);
        drop(self);
        child
    }

    fn take_child(&mut self, index: usize) -> Self {
        Self {
            expression: std::mem::replace(
                children::get_mut(&mut self.expression, index).expect("scalar child index"),
                ScalarExpr::Literal(Value::Null),
            ),
            memory: self
                .memory
                .as_mut()
                .map(|memory| memory.children.take(index).expect("owned scalar child")),
        }
    }

    // Reattach a detached child without reallocating its parent's payload or metadata slots.
    fn restore_child(&mut self, index: usize, child: Self) {
        let (expression, memory) = child.into_rewrite_parts();
        *children::get_mut(&mut self.expression, index).expect("scalar child index") = expression;
        if let Some(parent) = &mut self.memory {
            drop(parent.children.replace(index, memory));
        }
    }

    /// Rewrite immediate children without reallocating the parent's boxes or vectors. Each callback consumes one complete owner and must return an owner from the same production scope. Error or unwind destroys the private rewrite, including unvisited children; no partly rewritten tree escapes.
    pub fn map_children<E>(
        mut self,
        control: &ProductionControl<'_>,
        mut map: impl FnMut(usize, Self) -> std::result::Result<Self, E>,
    ) -> std::result::Result<Self, E>
    where
        E: From<CatalogRetentionError>,
    {
        self.assert_owner(control);
        control.check().map_err(CatalogRetentionError::from)?;
        for ordinal in 0..self.child_count() {
            control.check().map_err(CatalogRetentionError::from)?;
            let child = self.take_child(ordinal);
            let replacement = map(ordinal, child)?;
            replacement.assert_owner(control);
            control.check().map_err(CatalogRetentionError::from)?;
            self.restore_child(ordinal, replacement);
        }
        control.check().map_err(CatalogRetentionError::from)?;
        Ok(self)
    }

    /// Visit window FILTER before its specification, as in a complete SQL expression traversal. Child leases remain indexed in constructor order.
    pub(crate) fn map_query_children<E>(
        mut self,
        control: &ProductionControl<'_>,
        mut map: impl FnMut(Self) -> std::result::Result<Self, E>,
    ) -> std::result::Result<Self, E>
    where
        E: From<CatalogRetentionError>,
    {
        let ScalarExpr::WindowCall {
            args,
            filter: Some(_),
            ..
        } = &self.expression
        else {
            return self.map_children(control, |_, child| map(child));
        };
        let arguments = args.len();
        let filter = self.child_count() - 1;
        for position in (0..arguments)
            .chain(std::iter::once(filter))
            .chain(arguments..filter)
        {
            self = self.map_child(position, control, &mut map)?;
        }
        Ok(self)
    }

    /// Rewrite one immediate child while retaining all parent containers and sibling owners.
    pub fn map_child<E>(
        self,
        index: usize,
        control: &ProductionControl<'_>,
        map: impl FnOnce(Self) -> std::result::Result<Self, E>,
    ) -> std::result::Result<Self, E>
    where
        E: From<CatalogRetentionError>,
    {
        crate::catalog::work::inline(
            self.map_child_from(index, control, |child| std::future::ready(map(child))),
        )
    }

    /// Keep the original parent slot and sibling owners while one child replacement suspends.
    pub(crate) async fn map_child_from<E, F>(
        mut self,
        index: usize,
        control: &ProductionControl<'_>,
        map: impl FnOnce(Self) -> F,
    ) -> std::result::Result<Self, E>
    where
        E: From<CatalogRetentionError>,
        F: std::future::Future<Output = std::result::Result<Self, E>>,
    {
        self.assert_owner(control);
        control.check().map_err(CatalogRetentionError::from)?;
        let replacement = map(self.take_child(index)).await?;
        replacement.assert_owner(control);
        control.check().map_err(CatalogRetentionError::from)?;
        self.restore_child(index, replacement);
        Ok(self)
    }

    /// Freeze a completed rewrite. Surviving IR reservations become one immutable lease, while the temporary ownership metadata is destroyed and its capacity released.
    pub fn finish(self, control: &ProductionControl<'_>) -> Result<Produced<ScalarExpr>> {
        publication::Publication::new(self, control)?.finish(control)
    }

    fn assert_owner(&self, control: &ProductionControl<'_>) {
        match (&self.memory, control.budget()) {
            (Some(memory), Some(budget)) => assert!(
                memory.direct.budget().shares_allowance(budget),
                "different scalar production allowance"
            ),
            (None, None) => {}
            _ => panic!("controlled and ordinary scalar ownership must not be mixed"),
        }
    }
}

impl std::ops::Deref for OwnedScalarExpr {
    type Target = ScalarExpr;

    fn deref(&self) -> &Self::Target {
        &self.expression
    }
}

#[cfg(test)]
mod tests;
