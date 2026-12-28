//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable map generations with owner-supplied payload footprints and independent capture admission.

use super::map::SharedMapRetirement;
use super::{
    Budgeted, BudgetedSharedMap, BudgetedSharedMapBidirectionalIter, BudgetedSharedMapIter,
    BudgetedSharedMapSnapshot, MemoryBudget, MemoryError, PreparedSharedMapInsert,
};
use std::borrow::Borrow;

struct Entry<V> {
    value: V,
    payload_bytes: usize,
}

/// The owner supplies separately allocated key/value capacities at insertion and must keep those payloads immutable. The map maintains their sum with each successful publication; its construction allowance covers tree nodes, while each capture independently admits nodes and payloads.
pub struct RetainedMap<K, V> {
    values: BudgetedSharedMap<K, Entry<V>>,
    payload_bytes: usize,
}

/// Release immutable map roots one node at a time. Entries shared with another generation remain with their readers.
pub struct RetainedMapRetirement<K, V>(SharedMapRetirement<K, Entry<V>>);

impl<K, V> RetainedMapRetirement<K, V> {
    /// Retain the selected roots and admit the traversal before replacing their installed owners.
    pub fn prepare<const N: usize>(
        maps: [&RetainedMap<K, V>; N],
        memory: &MemoryBudget,
    ) -> Result<Self, MemoryError> {
        SharedMapRetirement::prepare(maps.map(|map| &map.values), memory).map(Self)
    }

    /// Transfer at most one last-owned entry with its original lease. Return true after the last node.
    pub fn advance(&mut self, release: impl FnOnce(Budgeted<(K, V)>)) -> bool {
        self.0.advance(|entry| {
            let ((key, entry), memory) = entry.into_parts();
            release(Budgeted::new((key, entry.value), memory));
        })
    }
}

/// A native owner admits the final payload before preparation and supplies that value after its external operation succeeds. The selected path and complete retained footprint are fixed until publication; abandoning this token changes neither the root nor its footprint.
pub struct PreparedRetainedMapInsert<'a, K, V> {
    insertion: PreparedSharedMapInsert<'a, K, Entry<V>>,
    footprint: &'a mut usize,
    payload_bytes: usize,
    total: usize,
}

impl<K, V> PreparedRetainedMapInsert<'_, K, V> {
    pub fn publish(self, value: V) {
        // Publication has no remaining comparisons or admission. Install the matching footprint before retirement can run the replaced value's destructor.
        *self.footprint = self.total;
        self.insertion.publish(Entry {
            value,
            payload_bytes: self.payload_bytes,
        });
    }
}

impl<K, V> Clone for RetainedMap<K, V> {
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            payload_bytes: self.payload_bytes,
        }
    }
}

impl<K, V> RetainedMap<K, V> {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self {
            values: BudgetedSharedMap::new(memory),
            payload_bytes: 0,
        }
    }

    pub fn budget(&self) -> &MemoryBudget {
        self.values.budget()
    }

    /// Finish private construction under its input allowance and select the allowance for subsequent mutations. Existing nodes and payloads retain their original reservations through every shared root; this transfer neither visits nor copies entries. Read-only captures keep their independent admission.
    pub fn into_mutation_budget(mut self, memory: &MemoryBudget) -> Self {
        self.values = self.values.into_mutation_budget(memory);
        self
    }

    /// Shared roots retain the same entries and their cached payload footprint.
    pub fn shares_root(&self, other: &Self) -> bool {
        self.values.shares_root(&other.values)
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> RetainedMapIter<'_, K, V> {
        RetainedMapIter(self.values.iter())
    }

    pub fn clear(&mut self) {
        self.values = BudgetedSharedMap::new(self.values.budget());
        self.payload_bytes = 0;
    }

    /// Complete reachable node, entry and owner-supplied payload bytes, computed from cached cardinality and footprint without traversing the root.
    pub fn retained_bytes(&self) -> Result<usize, MemoryError> {
        self.values
            .snapshot()
            .structural_bytes()?
            .checked_add(self.payload_bytes)
            .ok_or(MemoryError::SizeOverflow)
    }

    /// Capture takes constant work, allocates no tree nodes, and does not enumerate payloads. The returned lease must outlive its immutable root.
    pub fn capture(
        &self,
        memory: &MemoryBudget,
    ) -> Result<Budgeted<RetainedMapSnapshot<K, V>>, MemoryError> {
        let values = self.values.snapshot();
        let bytes = self.retained_bytes()?;
        Ok(Budgeted::new(
            RetainedMapSnapshot { values },
            memory.reserve(bytes)?,
        ))
    }
}

impl<K: Ord, V> RetainedMap<K, V> {
    pub fn first_from<Q: Ord + ?Sized>(&self, start: std::ops::Bound<&Q>) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        self.values
            .first_from(start)
            .map(|(key, entry)| (key, &entry.value))
    }

    pub fn last_before<Q: Ord + ?Sized>(&self, end: std::ops::Bound<&Q>) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        self.values
            .last_before(end)
            .map(|(key, entry)| (key, &entry.value))
    }

    /// Seek a lower bound without visiting earlier entries or allocating a cursor.
    pub fn range_from<Q: Ord + ?Sized>(
        &self,
        start: std::ops::Bound<&Q>,
    ) -> RetainedMapIter<'_, K, V>
    where
        K: Borrow<Q>,
    {
        RetainedMapIter(self.values.range_from(start))
    }

    pub fn iter_bidirectional(&self) -> RetainedMapBidirectionalIter<'_, K, V> {
        RetainedMapBidirectionalIter(self.values.iter_bidirectional())
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_key_value(key).map(|(_, value)| value)
    }

    /// Borrow the stored key and payload together from the same root.
    pub fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        self.values
            .get_key_value(key)
            .map(|(key, entry)| (key, &entry.value))
    }

    /// Borrow one original payload while its immutable search path retains the caller's comparison progress.
    pub async fn get_from<Q: ?Sized, C: super::MapKeyInput<Q, K>>(
        &self,
        key: &Q,
        input: &mut C,
    ) -> Result<Option<&V>, C::Error> {
        Ok(self
            .values
            .get_from(key, input)
            .await?
            .map(|entry| &entry.value))
    }

    /// Replace a matching key and its value together. Failed footprint or tree admission leaves the original root and footprint unchanged.
    pub fn insert(&mut self, key: K, value: V, payload_bytes: usize) -> Result<(), MemoryError> {
        self.prepare_insert(key, payload_bytes)?.publish(value);
        Ok(())
    }

    /// Admit a selected path and its final cached payload footprint before obtaining the value. The final value must retain the separately owned payload capacities supplied here.
    pub fn prepare_insert(
        &mut self,
        key: K,
        payload_bytes: usize,
    ) -> Result<PreparedRetainedMapInsert<'_, K, V>, MemoryError> {
        let previous = self.values.get(&key).map_or(0, |entry| entry.payload_bytes);
        let total = self
            .payload_bytes
            .checked_sub(previous)
            .and_then(|bytes| bytes.checked_add(payload_bytes))
            .ok_or(MemoryError::SizeOverflow)?;
        Ok(PreparedRetainedMapInsert {
            insertion: self.values.prepare_insert(key)?,
            footprint: &mut self.payload_bytes,
            payload_bytes,
            total,
        })
    }

    /// Select the previous footprint and complete insertion through retained comparisons. The exclusive borrow fixes both the root and cached footprint until infallible publication or abandonment.
    pub async fn prepare_insert_from<C>(
        &mut self,
        key: K,
        payload_bytes: usize,
        input: &mut C,
    ) -> Result<PreparedRetainedMapInsert<'_, K, V>, C::Error>
    where
        C: super::MapKeyInput<K>,
        C::Error: From<MemoryError>,
    {
        let previous = self
            .values
            .get_from(&key, input)
            .await?
            .map_or(0, |entry| entry.payload_bytes);
        let total = self
            .payload_bytes
            .checked_sub(previous)
            .and_then(|bytes| bytes.checked_add(payload_bytes))
            .ok_or(MemoryError::SizeOverflow)?;
        Ok(PreparedRetainedMapInsert {
            insertion: self.values.prepare_insert_from(key, input).await?,
            footprint: &mut self.payload_bytes,
            payload_bytes,
            total,
        })
    }

    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Result<bool, MemoryError>
    where
        K: Borrow<Q>,
    {
        let Some(previous) = self.values.get(key) else {
            return Ok(false);
        };
        let total = self.payload_bytes - previous.payload_bytes;
        self.values = self.values.with_remove(key)?;
        self.payload_bytes = total;
        Ok(true)
    }
}

impl<'a, K, V> IntoIterator for &'a RetainedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = RetainedMapIter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// An immutable root without a construction-budget handle or a mutable source owner.
pub struct RetainedMapSnapshot<K, V> {
    values: BudgetedSharedMapSnapshot<K, Entry<V>>,
}

impl<K, V> RetainedMapSnapshot<K, V> {
    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> RetainedMapIter<'_, K, V> {
        RetainedMapIter(self.values.iter())
    }
}

impl<K: Ord, V> RetainedMapSnapshot<K, V> {
    /// Select the least retained entry at a lower bound without allocating or visiting earlier entries.
    pub fn first_from<Q: Ord + ?Sized>(&self, start: std::ops::Bound<&Q>) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        self.values
            .first_from(start)
            .map(|(key, entry)| (key, &entry.value))
    }

    pub fn iter_bidirectional(&self) -> RetainedMapBidirectionalIter<'_, K, V> {
        RetainedMapBidirectionalIter(self.values.iter_bidirectional())
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.values.get(key).map(|entry| &entry.value)
    }
}

impl<'a, K, V> IntoIterator for &'a RetainedMapSnapshot<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = RetainedMapIter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Ordered borrowed entries without an allocation or an additional retained root.
pub struct RetainedMapIter<'a, K, V>(BudgetedSharedMapIter<'a, K, Entry<V>>);

impl<'a, K, V> Iterator for RetainedMapIter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(key, entry)| (key, &entry.value))
    }
}

#[cfg(test)]
mod tests;

/// Ordered borrowed entries with constant cursor space and logarithmic work per step.
pub struct RetainedMapBidirectionalIter<'a, K, V>(
    BudgetedSharedMapBidirectionalIter<'a, K, Entry<V>>,
);

impl<'a, K: Ord, V> Iterator for RetainedMapBidirectionalIter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(key, entry)| (key, &entry.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K: Ord, V> DoubleEndedIterator for RetainedMapBidirectionalIter<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.0.next_back().map(|(key, entry)| (key, &entry.value))
    }
}

impl<K: Ord, V> ExactSizeIterator for RetainedMapBidirectionalIter<'_, K, V> {}
impl<K: Ord, V> std::iter::FusedIterator for RetainedMapBidirectionalIter<'_, K, V> {}
