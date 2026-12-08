//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read-only observations of exposed allocation layouts, independent of admission charges.

use super::{BudgetedMap, BudgetedVec, MemoryBudget, MemoryError, Produced, ProductionControl};
use crate::ValueRetentionError;
use std::sync::Arc;

/// Live value layouts and their exposed allocation capacity. Stack storage and allocator bookkeeping are not part of the observation; each owning interface defines which retained resources belong to its scope.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AllocationUsage {
    pub used_bytes: usize,
    pub allocated_bytes: usize,
}

/// Describe allocations retained in this owner's scope. Inline fields belong to their enclosing allocation; included shared resources must register with `shared_owner` before visiting their payload. Implementations must neither copy nor evaluate the observed value.
pub trait ObserveAllocations {
    /// Whether a value of this type can retain an allocation beyond its inline storage. Sequences of inline-only values require a single buffer observation.
    fn may_own_allocations() -> bool
    where
        Self: Sized,
    {
        true
    }

    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError>;
}

trait Sequence {
    fn at(&self, index: usize) -> Option<&dyn ObserveAllocations>;
}

enum Pending<'a> {
    Value(&'a dyn ObserveAllocations),
    Sequence(&'a dyn Sequence, usize),
    ValueMap(std::collections::btree_map::Iter<'a, String, crate::Value>),
    Children(
        Box<dyn Iterator<Item = &'a dyn ObserveAllocations> + 'a>,
        Option<super::MemoryReservation>,
    ),
}

/// An iterative borrowed traversal. Its admitted stack is diagnostic workspace and is never included in the observed owner's totals. Sequences retain one cursor, so workspace follows nesting depth rather than vector width.
pub struct AllocationObserver<'a, 'control> {
    usage: AllocationUsage,
    blocks: usize,
    pending: BudgetedVec<Pending<'a>>,
    shared: BudgetedMap<usize, ()>,
    control: ProductionControl<'control>,
}

impl AllocationUsage {
    pub fn measure(
        owner: &dyn ObserveAllocations,
        control: &ProductionControl<'_>,
    ) -> Result<Self, ValueRetentionError> {
        Self::measure_with_block_count(owner, control).map(|(usage, _)| usage)
    }

    /// Return the byte totals and the number of distinct nonempty allocation extents visited by the same observation.
    pub fn measure_with_block_count(
        owner: &dyn ObserveAllocations,
        control: &ProductionControl<'_>,
    ) -> Result<(Self, usize), ValueRetentionError> {
        let [extents] = Self::measure_parts([owner], control)?;
        Ok(extents)
    }

    /// Attribute a shared allocation to the first owner that reaches it. All owners are borrowed together so the observed allocation identities stay live throughout the traversal.
    pub fn measure_parts<const N: usize>(
        owners: [&dyn ObserveAllocations; N],
        control: &ProductionControl<'_>,
    ) -> Result<[(Self, usize); N], ValueRetentionError> {
        let mut parts = [(Self::default(), 0); N];
        Self::measure_each(owners.into_iter().enumerate(), control, |index, extents| {
            parts[index] = extents;
            Ok::<_, ValueRetentionError>(())
        })?;
        Ok(parts)
    }

    /// Partition one live graph among any number of named owners. Each shared extent belongs to the first owner retaining it. Borrowing every root for the same lifetime keeps addresses valid across owners.
    pub fn measure_each<'a, T, E: From<ValueRetentionError>>(
        owners: impl IntoIterator<Item = (T, &'a dyn ObserveAllocations)>,
        control: &ProductionControl<'_>,
        mut report: impl FnMut(T, (Self, usize)) -> Result<(), E>,
    ) -> Result<(), E> {
        control.check()?;
        let ordinary;
        let budget = if let Some(budget) = control.budget() {
            budget
        } else {
            ordinary = MemoryBudget::new(usize::MAX);
            &ordinary
        };
        let mut observer = AllocationObserver {
            usage: Self::default(),
            blocks: 0,
            pending: BudgetedVec::new(budget),
            shared: BudgetedMap::new(budget),
            control: *control,
        };
        for (name, owner) in owners {
            observer.child(owner)?;
            observer.drain()?;
            let extents = (
                std::mem::take(&mut observer.usage),
                std::mem::take(&mut observer.blocks),
            );
            report(name, extents)?;
        }
        Ok(())
    }
}

impl<'a> AllocationObserver<'a, '_> {
    fn drain(&mut self) -> Result<(), ValueRetentionError> {
        while let Some(pending) = self.pending.pop() {
            self.control.check()?;
            match pending {
                Pending::Value(value) => value.observe_allocations(self)?,
                Pending::Sequence(values, index) => {
                    if let Some(value) = values.at(index) {
                        self.pending.push(Pending::Sequence(values, index + 1))?;
                        self.child(value)?;
                    }
                }
                Pending::ValueMap(mut entries) => {
                    if let Some((key, value)) = entries.next() {
                        self.pending.push(Pending::ValueMap(entries))?;
                        self.child(key)?;
                        self.child(value)?;
                    }
                }
                Pending::Children(mut children, memory) => {
                    if let Some(child) = children.next() {
                        self.pending.push(Pending::Children(children, memory))?;
                        self.child(child)?;
                    }
                }
            }
        }
        Ok(())
    }
    /// Visit heterogeneous map entries in place with one cursor, irrespective of the entry count.
    pub fn entries<K: ObserveAllocations + 'a, V: ObserveAllocations + 'a>(
        &mut self,
        entries: impl ExactSizeIterator<Item = (&'a K, &'a V)> + 'a,
    ) -> Result<(), ValueRetentionError> {
        self.control.check()?;
        if entries.len() != 0 {
            let children = entries.flat_map(|(key, value)| {
                [
                    key as &dyn ObserveAllocations,
                    value as &dyn ObserveAllocations,
                ]
            });
            self.iter_children(children)?;
        }
        Ok(())
    }

    /// Visit borrowed elements of an opaque collection without allocating a slot per element.
    pub fn elements<T: ObserveAllocations + 'a>(
        &mut self,
        values: impl ExactSizeIterator<Item = &'a T> + 'a,
    ) -> Result<(), ValueRetentionError> {
        self.control.check()?;
        if values.len() != 0 {
            self.iter_children(values.map(|value| value as &dyn ObserveAllocations))?;
        }
        Ok(())
    }

    fn iter_children(
        &mut self,
        children: impl Iterator<Item = &'a dyn ObserveAllocations> + 'a,
    ) -> Result<(), ValueRetentionError> {
        let memory = self.control.reserve(size_of_val(&children))?;
        self.pending
            .push(Pending::Children(Box::new(children), memory))?;
        Ok(())
    }
    /// Standard B-tree layouts are opaque; visit exposed document key/value payloads through one borrowed iterator without a width-sized queue.
    pub(crate) fn value_map(
        &mut self,
        values: &'a std::collections::BTreeMap<String, crate::Value>,
    ) -> Result<(), ValueRetentionError> {
        self.control.check()?;
        self.pending.push(Pending::ValueMap(values.iter()))?;
        Ok(())
    }

    /// Visit a retained allocation once even when several immutable handles reach it. The borrowed graph keeps every registered identity alive for the complete observation.
    pub fn shared_owner<T: ?Sized>(&mut self, owner: &'a T) -> Result<bool, ValueRetentionError> {
        self.control.check()?;
        let identity = std::ptr::from_ref(owner).cast::<()>() as usize;
        if self.shared.contains_key(&identity) {
            return Ok(false);
        }
        self.shared.insert(identity, ())?;
        Ok(true)
    }

    pub fn child(&mut self, value: &'a dyn ObserveAllocations) -> Result<(), ValueRetentionError> {
        self.control.check()?;
        self.pending.push(Pending::Value(value))?;
        Ok(())
    }

    /// Add the exposed extent of an allocation; this is an observation, never a reservation or a replacement for producer admission.
    pub fn allocation(&mut self, used: usize, capacity: usize) -> Result<(), ValueRetentionError> {
        self.control.check()?;
        assert!(used <= capacity, "initialized allocation exceeds capacity");
        self.usage.used_bytes = self
            .usage
            .used_bytes
            .checked_add(used)
            .ok_or(MemoryError::SizeOverflow)?;
        self.usage.allocated_bytes = self
            .usage
            .allocated_bytes
            .checked_add(capacity)
            .ok_or(MemoryError::SizeOverflow)?;
        self.blocks = self
            .blocks
            .checked_add(usize::from(capacity != 0))
            .ok_or(MemoryError::SizeOverflow)?;
        Ok(())
    }

    pub fn buffer<T>(&mut self, len: usize, capacity: usize) -> Result<(), ValueRetentionError> {
        let bytes = |count: usize| {
            count
                .checked_mul(size_of::<T>())
                .ok_or(MemoryError::SizeOverflow)
        };
        self.allocation(bytes(len)?, bytes(capacity)?)
    }

    pub fn vector<T: ObserveAllocations>(
        &mut self,
        values: &'a Vec<T>,
    ) -> Result<(), ValueRetentionError> {
        self.sequence::<T>(values, values.len(), values.capacity())
    }

    fn sequence<T: ObserveAllocations>(
        &mut self,
        values: &'a dyn Sequence,
        len: usize,
        capacity: usize,
    ) -> Result<(), ValueRetentionError> {
        self.buffer::<T>(len, capacity)?;
        self.sequence_children::<T>(values, len)
    }

    fn sequence_children<T: ObserveAllocations>(
        &mut self,
        values: &'a dyn Sequence,
        len: usize,
    ) -> Result<(), ValueRetentionError> {
        if T::may_own_allocations() && len != 0 {
            self.pending.push(Pending::Sequence(values, 0))?;
        }
        Ok(())
    }
}

impl ObserveAllocations for String {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.allocation(self.len(), self.capacity())
    }
}

// The borrowed text is static and owns no allocation in the observed resource.
impl ObserveAllocations for &'static str {
    fn observe_allocations<'a>(
        &'a self,
        _: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        Ok(())
    }
}

impl ObserveAllocations for std::path::PathBuf {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.allocation(self.as_os_str().len(), self.capacity())
    }
}

impl<K: ObserveAllocations, V: ObserveAllocations> ObserveAllocations
    for std::collections::BTreeMap<K, V>
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        // The standard tree exposes the entries, but its node layout is private.
        observer.entries(self.iter())
    }
}

impl<T: ObserveAllocations> ObserveAllocations for std::collections::BTreeSet<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.elements(self.iter())
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Arc<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        if observer.shared_owner(self.as_ref())? {
            observer.allocation(size_of::<T>(), size_of::<T>())?;
            observer.child(self.as_ref())?;
        }
        Ok(())
    }
}

impl ObserveAllocations for Arc<str> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        if !self.is_empty() && observer.shared_owner(self.as_ref())? {
            observer.allocation(self.len(), self.len())?;
        }
        Ok(())
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Produced<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&**self)
    }
}

impl<T: ObserveAllocations> ObserveAllocations for super::Budgeted<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&**self)
    }
}

impl<T: ObserveAllocations> Sequence for Vec<T> {
    fn at(&self, index: usize) -> Option<&dyn ObserveAllocations> {
        self.get(index)
            .map(|value| value as &dyn ObserveAllocations)
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Vec<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.vector(self)
    }
}

impl<A: smallvec::Array> Sequence for smallvec::SmallVec<A>
where
    A::Item: ObserveAllocations,
{
    fn at(&self, index: usize) -> Option<&dyn ObserveAllocations> {
        self.get(index)
            .map(|value| value as &dyn ObserveAllocations)
    }
}

impl<A: smallvec::Array> ObserveAllocations for smallvec::SmallVec<A>
where
    A::Item: ObserveAllocations,
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        if self.spilled() {
            observer.buffer::<A::Item>(self.len(), self.capacity())?;
        }
        observer.sequence_children::<A::Item>(self, self.len())
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Box<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.allocation(size_of::<T>(), size_of::<T>())?;
        observer.child(self.as_ref())
    }
}

impl ObserveAllocations for Box<str> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.allocation(self.len(), self.len())
    }
}

impl<T: ObserveAllocations> Sequence for Box<[T]> {
    fn at(&self, index: usize) -> Option<&dyn ObserveAllocations> {
        self.get(index)
            .map(|value| value as &dyn ObserveAllocations)
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Box<[T]> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.sequence::<T>(self, self.len(), self.len())
    }
}

impl<T: ObserveAllocations> Sequence for Arc<[T]> {
    fn at(&self, index: usize) -> Option<&dyn ObserveAllocations> {
        self.get(index)
            .map(|value| value as &dyn ObserveAllocations)
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Arc<[T]> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        if !self.is_empty() && observer.shared_owner(self.as_ref())? {
            observer.sequence::<T>(self, self.len(), self.len())?;
        }
        Ok(())
    }
}

impl<K: ObserveAllocations, V: ObserveAllocations, H> ObserveAllocations
    for std::collections::HashMap<K, V, H>
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.buffer::<(K, V)>(self.len(), self.capacity())?;
        observer.entries(self.iter())
    }
}

impl<const N: usize> ObserveAllocations for [u8; N] {
    fn may_own_allocations() -> bool {
        false
    }

    fn observe_allocations<'a>(
        &'a self,
        _: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        Ok(())
    }
}

impl<T: ObserveAllocations> ObserveAllocations for Option<T> {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        if let Some(value) = self {
            observer.child(value)?;
        }
        Ok(())
    }
}

impl<A: ObserveAllocations, B: ObserveAllocations> ObserveAllocations for (A, B) {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&self.0)?;
        observer.child(&self.1)
    }
}

macro_rules! inline {
    ($($ty:ty),* $(,)?) => {$ (
        impl ObserveAllocations for $ty {
            fn may_own_allocations() -> bool { false }
            fn observe_allocations<'a>(&'a self, _: &mut AllocationObserver<'a, '_>) -> Result<(), ValueRetentionError> { Ok(()) }
        }
    )*};
}
inline!(
    (),
    crate::catalog_identity::CatalogObjectIdentity,
    crate::catalog_role::RoleAttribute,
    crate::catalog_role::RoleIdentity,
    bool,
    u8,
    i8,
    u16,
    i16,
    u32,
    i32,
    u64,
    i64,
    usize,
    isize,
    f32,
    f64
);

#[cfg(test)]
mod tests;
