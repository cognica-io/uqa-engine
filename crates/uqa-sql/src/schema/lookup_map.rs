//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordinary hashing and retained sorted lookup preserve the same column identities and immutable ownership.

use std::{
    borrow::Borrow,
    collections::{hash_map, HashMap},
    fmt,
    hash::Hash,
    sync::Arc,
};
use uqa_core::memory::{
    BudgetedHashIndex, BudgetedHashIndexIter, OwnedMap, Produced, ProductionControl,
};

type Ordinary<K, V> = HashMap<K, V, ahash::RandomState>;
type Admitted<K, V> = Arc<Produced<RetainedIndex<K, V>>>;

pub(super) mod retirement;

pub(crate) enum RetainedIndex<K, V> {
    Hash(BudgetedHashIndex<K, V, ahash::RandomState>),
    Sorted(Vec<(Produced<K>, Produced<V>)>),
}

impl<K, V> RetainedIndex<K, V> {
    fn iter(&self) -> SchemaMapIter<'_, K, V> {
        match self {
            Self::Hash(map) => SchemaMapIter::Admitted(map.iter()),
            Self::Sorted(map) => SchemaMapIter::Sorted(map.iter()),
        }
    }
}

pub(crate) enum SchemaMap<K, V> {
    Ordinary(Ordinary<K, V>),
    Admitted(Admitted<K, V>),
}

impl<K: uqa_core::memory::ObserveAllocations, V: uqa_core::memory::ObserveAllocations>
    uqa_core::memory::ObserveAllocations for SchemaMap<K, V>
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match self {
            Self::Ordinary(map) => observer.child(map),
            Self::Admitted(map) => observer.child(map),
        }
    }
}

impl<K: uqa_core::memory::ObserveAllocations, V: uqa_core::memory::ObserveAllocations>
    uqa_core::memory::ObserveAllocations for RetainedIndex<K, V>
{
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match self {
            Self::Hash(map) => observer.child(map),
            Self::Sorted(entries) => observer.child(entries),
        }
    }
}

impl<K, V> SchemaMap<K, V> {
    pub(crate) fn with_hasher(hasher: ahash::RandomState) -> Self {
        Self::Ordinary(HashMap::with_hasher(hasher))
    }
    pub(crate) fn with_capacity_and_hasher(capacity: usize, hasher: ahash::RandomState) -> Self {
        Self::Ordinary(HashMap::with_capacity_and_hasher(capacity, hasher))
    }
    fn from_index(
        index: Produced<RetainedIndex<K, V>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, crate::SQLError> {
        if index.iter().len() == 0 {
            return Ok(Self::default());
        }
        Ok(Self::Admitted(index.into_shared(control)?))
    }
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Ordinary(map) => map.len(),
            Self::Admitted(map) => map.iter().len(),
        }
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub(crate) fn iter(&self) -> SchemaMapIter<'_, K, V> {
        match self {
            Self::Ordinary(map) => SchemaMapIter::Ordinary(map.iter()),
            Self::Admitted(map) => map.iter(),
        }
    }
    pub(crate) fn keys(&self) -> impl ExactSizeIterator<Item = &K> {
        self.iter().map(|(key, _)| key)
    }
    pub(crate) fn values(&self) -> impl ExactSizeIterator<Item = &V> {
        self.iter().map(|(_, value)| value)
    }

    /// Freeze completed ordered keys into an immutable lookup index one entry at a time. Iteration then borrows a slice without allocating a traversal stack.
    pub(in crate::schema) async fn from_ordered(
        index: OwnedMap<K, Produced<V>>,
        control: &ProductionControl<'_>,
        input: &mut (impl crate::catalog::CatalogWork + Send),
    ) -> Result<Self, crate::SQLError> {
        control.check()?;
        let mut entries = uqa_core::memory::ProductionVec::new(*control);
        entries.reserve(index.len())?;
        let mut index = index.into_iter();
        loop {
            input.checkpoint().await?;
            control.check()?;
            let Some(entry) = index.next_retained() else {
                break;
            };
            entries.push_produced(control.finish(entry, control.empty_reservation())?)?;
        }
        let (entries, memory) = entries.finish()?.into_parts();
        Self::from_index(
            control.finish(RetainedIndex::Sorted(entries), memory)?,
            control,
        )
    }
}

impl<K: Ord + Hash, V> SchemaMap<K, V> {
    pub(crate) fn from_produced(
        entries: impl IntoIterator<Item = Result<(Produced<K>, Produced<V>), crate::SQLError>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, crate::SQLError> {
        Self::from_produced_with_capacity(0, entries, control)
    }

    pub(in crate::schema) fn from_produced_with_capacity(
        distinct_keys: usize,
        entries: impl IntoIterator<Item = Result<(Produced<K>, Produced<V>), crate::SQLError>>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, crate::SQLError> {
        control.check()?;
        if let Some(budget) = control.budget() {
            let entries = entries.into_iter().map(|entry| {
                let (key, value) = entry?;
                Ok((
                    key.into_budgeted()
                        .unwrap_or_else(|_| panic!("admitted schema key")),
                    value
                        .into_budgeted()
                        .unwrap_or_else(|_| panic!("admitted schema value")),
                ))
            });
            let index = BudgetedHashIndex::build_with_capacity(
                budget,
                ahash::RandomState::default(),
                distinct_keys,
                entries,
                || control.check().map_err(crate::SQLError::from),
            )?;
            Self::from_index(
                control.finish(RetainedIndex::Hash(index), control.empty_reservation())?,
                control,
            )
        } else {
            let mut map = HashMap::with_hasher(ahash::RandomState::default());
            map.try_reserve(distinct_keys)
                .map_err(uqa_core::memory::MemoryError::from)?;
            for entry in entries {
                let (key, value) = entry?;
                map.insert(
                    key.into_uncontrolled()
                        .unwrap_or_else(|_| panic!("ordinary schema key")),
                    value
                        .into_uncontrolled()
                        .unwrap_or_else(|_| panic!("ordinary schema value")),
                );
            }
            Ok(Self::Ordinary(map))
        }
    }

    pub(crate) fn get<Q: Ord + Hash + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        match self {
            Self::Ordinary(map) => map.get(key),
            Self::Admitted(map) => match &***map {
                RetainedIndex::Hash(map) => map.get(key),
                RetainedIndex::Sorted(map) => map
                    .binary_search_by(|(stored, _)| <K as Borrow<Q>>::borrow(&**stored).cmp(key))
                    .ok()
                    .map(|position| &*map[position].1),
            },
        }
    }
    pub(crate) fn contains_key<Q: Ord + Hash + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.get(key).is_some()
    }
}

impl<K: Ord + Hash + Clone, V: Clone> SchemaMap<K, V> {
    /// The ordinary API produces its own mutable generation. Controlled producers publish completed indexes through `from_admitted` and never allocate through these infallible mutation methods.
    fn ordinary_mutation(&mut self) -> &mut Ordinary<K, V> {
        if let Self::Admitted(index) = self {
            *self = Self::Ordinary(
                index
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
        }
        let Self::Ordinary(map) = self else {
            unreachable!("ordinary generation was produced")
        };
        map
    }
    pub(crate) fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.ordinary_mutation().insert(key, value)
    }
    pub(crate) fn remove<Q: Ord + Hash + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.ordinary_mutation().remove(key)
    }
    pub(crate) fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.ordinary_mutation().retain(keep);
    }
    pub(crate) fn entry(&mut self, key: K) -> hash_map::Entry<'_, K, V> {
        self.ordinary_mutation().entry(key)
    }
}

impl<K, V> Default for SchemaMap<K, V> {
    fn default() -> Self {
        Self::with_hasher(ahash::RandomState::default())
    }
}
impl<K: Clone, V: Clone> Clone for SchemaMap<K, V> {
    fn clone(&self) -> Self {
        match self {
            Self::Ordinary(map) => Self::Ordinary(map.clone()),
            Self::Admitted(map) => Self::Admitted(map.clone()),
        }
    }
}
impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for SchemaMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
impl<K: Ord + Hash, V: PartialEq> PartialEq for SchemaMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len()
            && self
                .iter()
                .all(|(key, value)| other.get(key) == Some(value))
    }
}
impl<K: Ord + Hash, V: Eq> Eq for SchemaMap<K, V> {}
impl<K: Eq + Hash, V> FromIterator<(K, V)> for SchemaMap<K, V> {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(entries: T) -> Self {
        Self::Ordinary(entries.into_iter().collect())
    }
}
impl<K: Ord + Hash + Clone, V: Clone> Extend<(K, V)> for SchemaMap<K, V> {
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, entries: T) {
        self.ordinary_mutation().extend(entries);
    }
}
impl<K: Ord + Hash + Borrow<Q>, V, Q: Ord + Hash + ?Sized> std::ops::Index<&Q> for SchemaMap<K, V> {
    type Output = V;
    fn index(&self, key: &Q) -> &Self::Output {
        self.get(key).expect("missing schema map key")
    }
}
impl<K: Eq + Hash + Clone, V: Clone> IntoIterator for SchemaMap<K, V> {
    type Item = (K, V);
    type IntoIter = hash_map::IntoIter<K, V>;
    fn into_iter(self) -> Self::IntoIter {
        match self {
            Self::Ordinary(map) => map.into_iter(),
            Self::Admitted(map) => map
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Ordinary<_, _>>()
                .into_iter(),
        }
    }
}
impl<'a, K, V> IntoIterator for &'a SchemaMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = SchemaMapIter<'a, K, V>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub(crate) enum SchemaMapIter<'a, K, V> {
    Ordinary(hash_map::Iter<'a, K, V>),
    Admitted(BudgetedHashIndexIter<'a, K, V>),
    Sorted(std::slice::Iter<'a, (Produced<K>, Produced<V>)>),
}
impl<'a, K, V> Iterator for SchemaMapIter<'a, K, V> {
    type Item = (&'a K, &'a V);
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Ordinary(iter) => iter.next(),
            Self::Admitted(iter) => iter.next(),
            Self::Sorted(iter) => iter.next().map(|(key, value)| (&**key, &**value)),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Ordinary(iter) => iter.size_hint(),
            Self::Admitted(iter) => iter.size_hint(),
            Self::Sorted(iter) => iter.size_hint(),
        }
    }
}
impl<K, V> ExactSizeIterator for SchemaMapIter<'_, K, V> {}
impl<K, V> std::iter::FusedIterator for SchemaMapIter<'_, K, V> {}
