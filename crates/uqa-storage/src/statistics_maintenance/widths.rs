//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cumulative datum bytes in heap attribute order. Physical attribute numbers survive column renames and holes left by DROP COLUMN.

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uqa_core::memory::{
    AllocationObserver, Budgeted, BudgetedVec, MemoryError, ObserveAllocations,
};

/// A captured generation shares its allocation, including the original input
/// allowance. The first write to a restored generation detaches it.
#[derive(Clone, Debug, Default)]
pub struct AttributeBytes(Counters);

#[derive(Clone, Debug, Default)]
enum Counters {
    #[default]
    Empty,
    Owned(Arc<Vec<u64>>),
    Captured(Arc<Budgeted<Vec<u64>>>),
}

impl AttributeBytes {
    pub(super) const MAX_LEN: usize = i16::MAX as usize;

    pub(super) fn captured(values: BudgetedVec<u64>) -> Result<Self, MemoryError> {
        if values.is_empty() {
            return Ok(Self::default());
        }
        let (values, memory) = values.into_parts();
        Ok(Self(Counters::Captured(
            Budgeted::new(values, memory).into_shared()?,
        )))
    }

    pub(super) fn values(&self) -> &[u64] {
        match &self.0 {
            Counters::Empty => &[],
            Counters::Owned(bytes) => bytes,
            Counters::Captured(bytes) => bytes,
        }
    }

    /// The sole allocation owner is a shared vector. Images already retain
    /// its admitted size, including the shared header.
    pub(super) fn retained_bytes(&self) -> usize {
        match &self.0 {
            Counters::Empty => 0,
            Counters::Owned(values) => {
                size_of_val(values.as_ref()) + values.capacity() * size_of::<u64>()
            }
            Counters::Captured(values) => values.reserved_bytes(),
        }
    }

    fn writable(&mut self, len: usize) -> &mut Vec<u64> {
        if !matches!(self.0, Counters::Owned(_)) {
            self.0 = Counters::Owned(Arc::new(self.values().to_vec()));
        }
        let Counters::Owned(values) = &mut self.0 else {
            unreachable!()
        };
        let values = Arc::make_mut(values);
        if values.len() < len {
            values.resize(len, 0);
        }
        values
    }

    /// Every contribution belongs to the same new version as the write
    /// counter. Fixed-width columns need no counters.
    pub fn record(&mut self, fields: &[(i16, u64)]) {
        for &(number, size) in fields {
            if let Ok(len @ 1..) = usize::try_from(number) {
                let slot = &mut self.writable(len)[len - 1];
                *slot = slot.saturating_add(size);
            }
        }
    }

    pub fn extend(&mut self, delta: &Self) {
        let fields = delta.values();
        if !fields.is_empty() {
            for (value, bytes) in self.writable(fields.len()).iter_mut().zip(fields) {
                *value = value.saturating_add(*bytes);
            }
        }
    }

    pub(super) fn rebase(before: &Self, after: &Self, current: &Self) -> Option<Self> {
        let prior = before.values();
        let new = after.values();
        if new.len() < prior.len() {
            return None;
        }
        let mut result = current.clone();
        if prior != new {
            for (index, (slot, bytes)) in result.writable(new.len()).iter_mut().zip(new).enumerate()
            {
                let updated = bytes.checked_sub(prior.get(index).copied().unwrap_or_default())?;
                *slot = slot.checked_add(updated)?;
            }
        }
        Some(result)
    }

    /// Missing counters leave the declared or analyzed width in effect.
    pub fn average(&self, number: i16, writes: u64) -> Option<u64> {
        let offset = usize::try_from(number).ok()?.checked_sub(1)?;
        let bytes = *self.values().get(offset)?;
        (bytes != 0 && writes != 0).then(|| bytes.div_ceil(writes))
    }
}

impl PartialEq for AttributeBytes {
    fn eq(&self, other: &Self) -> bool {
        self.values() == other.values()
    }
}

impl Eq for AttributeBytes {}

impl ObserveAllocations for AttributeBytes {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        match &self.0 {
            Counters::Empty => Ok(()),
            Counters::Owned(bytes) => observer.child(bytes),
            Counters::Captured(bytes) => observer.child(bytes),
        }
    }
}

impl Serialize for AttributeBytes {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.values().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for AttributeBytes {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let values = Vec::<u64>::deserialize(deserializer)?;
        if values.len() > Self::MAX_LEN {
            return Err(serde::de::Error::custom("heap attribute number overflow"));
        }
        Ok(Self(if values.is_empty() {
            Counters::Empty
        } else {
            Counters::Owned(Arc::new(values))
        }))
    }
}
