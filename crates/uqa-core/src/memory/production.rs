//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordinary and admitted producers share constructors while output and temporary leases stay separate.

use super::{Budgeted, MemoryBudget, MemoryReservation};
use crate::{CancellationToken, Value, ValueRetentionError};

mod map;
mod owned;
mod small_vec;
mod string;
mod value;
mod vec;
pub use map::ProductionMap;
pub use owned::OwnedProductionControl;
pub use small_vec::ProductionSmallVec;
pub use string::ProductionString;
pub use vec::ProductionVec;

/// Allocation and cancellation inputs borrowed for one production call. An ordinary call has no allowance or cancellation scope; a controlled call preserves both the original retained owner and the invoking reader.
#[derive(Debug, Clone, Copy)]
pub struct ProductionControl<'a> {
    budget: Option<&'a MemoryBudget>,
    original: Option<&'a CancellationToken>,
    invoking: Option<&'a CancellationToken>,
}

impl<'a> ProductionControl<'a> {
    /// Bridge the existing copy API's allowance; its caller-owned cancellation callback remains active in the copier.
    pub(crate) fn with_budget(budget: &'a MemoryBudget) -> Self {
        Self {
            budget: Some(budget),
            original: None,
            invoking: None,
        }
    }

    pub const fn uncontrolled() -> Self {
        Self {
            budget: None,
            original: None,
            invoking: None,
        }
    }

    pub fn new(
        budget: &'a MemoryBudget,
        original: &'a CancellationToken,
        invoking: &'a CancellationToken,
    ) -> Self {
        Self {
            budget: Some(budget),
            original: Some(original),
            // Clones share both cancellation and deferral state. Retain and
            // poll each independent signal once per production checkpoint.
            invoking: (!original.shares_signal(invoking)).then_some(invoking),
        }
    }

    /// Bound one nested producer without losing either cancellation owner.
    /// Retained child results continue to charge their enclosing allowance.
    pub fn with_limit<T>(&self, bytes: usize, run: impl FnOnce(ProductionControl<'_>) -> T) -> T {
        let budget = self
            .budget
            .map_or_else(|| MemoryBudget::new(bytes), |parent| parent.child(bytes));
        run(ProductionControl {
            budget: Some(&budget),
            original: self.original,
            invoking: self.invoking,
        })
    }

    pub(crate) fn with_value_decoder<T>(
        &self,
        read: impl FnOnce(crate::JSONValueDecoder<'_>) -> T,
    ) -> T {
        let ordinary;
        let memory = if let Some(memory) = self.budget {
            memory
        } else {
            ordinary = MemoryBudget::new(usize::MAX);
            &ordinary
        };
        let local;
        let original = if let Some(original) = self.original {
            original
        } else {
            local = CancellationToken::new();
            &local
        };
        read(
            crate::JSONValueDecoder::new(memory, original)
                .with_invoking_cancellation(self.invoking.unwrap_or(original)),
        )
    }

    pub fn budget(&self) -> Option<&'a MemoryBudget> {
        self.budget
    }

    /// Decode a framed value with the producer's allocation limit and both
    /// cancellation owners active at every input poll.
    pub fn decode_image<T, E, F>(&self, reader: &mut dyn std::io::Read, create: F) -> Result<T, E>
    where
        E: From<crate::image_io::ImageIoError>,
        F: for<'b> AsyncFnOnce(crate::image_io::AsyncImageInput<'b>) -> Result<T, E>,
    {
        use crate::image_io::decode_image;
        let ordinary;
        let memory = if let Some(memory) = self.budget {
            memory
        } else {
            ordinary = MemoryBudget::new(usize::MAX);
            &ordinary
        };
        match (self.original, self.invoking) {
            (Some(owner), Some(caller)) => {
                decode_image(reader, memory, owner, async |mut input| {
                    input.with_scope(memory, caller, create).await
                })
            }
            (Some(token), _) | (_, Some(token)) => decode_image(reader, memory, token, create),
            (None, None) => decode_image(reader, memory, &CancellationToken::new(), create),
        }
    }

    #[inline]
    pub fn check_cancellation(&self) -> Result<(), crate::QueryCancelled> {
        if let Some(original) = self.original {
            original.check()?;
        }
        if let Some(invoking) = self.invoking {
            invoking.check()?;
        }
        Ok(())
    }

    #[inline]
    pub fn check(&self) -> Result<(), ValueRetentionError> {
        self.check_cancellation().map_err(Into::into)
    }

    pub fn empty_reservation(&self) -> Option<MemoryReservation> {
        self.budget.map(MemoryBudget::empty_reservation)
    }

    /// Admit an explicitly known allocation layout before its constructor runs.
    pub fn reserve(&self, bytes: usize) -> Result<Option<MemoryReservation>, ValueRetentionError> {
        self.check()?;
        self.budget
            .map(|budget| budget.reserve(bytes).map_err(Into::into))
            .transpose()
    }

    /// Transfer two leases for allocations already owned by the same composite result. This does not produce, copy or replace a value.
    pub fn combine(
        &self,
        left: Option<MemoryReservation>,
        right: Option<MemoryReservation>,
    ) -> Option<MemoryReservation> {
        self.assert_owner(left.as_ref());
        self.assert_owner(right.as_ref());
        match (left, right) {
            (Some(mut left), Some(right)) => {
                left.absorb(right);
                Some(left)
            }
            (None, None) => None,
            _ => unreachable!("production ownership modes were checked"),
        }
    }

    #[inline]
    fn verify_finish(&self, memory: Option<&MemoryReservation>) -> Result<(), ValueRetentionError> {
        self.assert_owner(memory);
        self.check()?;
        Ok(())
    }

    fn prepare_shared_header(
        &self,
        memory: Option<&MemoryReservation>,
        bytes: usize,
    ) -> Result<Option<MemoryReservation>, ValueRetentionError> {
        self.assert_owner(memory);
        self.reserve(bytes)
    }

    /// Associate a value with leases acquired by its constructors. Every owned allocation must already belong to the supplied reservation. The explicit pair prevents a representation-changing closure from silently introducing new payloads; callers must construct and admit those payloads at their owner.
    pub fn finish<T>(
        &self,
        value: T,
        memory: Option<MemoryReservation>,
    ) -> Result<Produced<T>, ValueRetentionError> {
        let output = Produced { value, memory };
        self.verify_finish(output.memory.as_ref())?;
        Ok(output)
    }

    /// Accept a completed value from an external producer whose construction is outside this resource scope. This admission boundary retains its exposed owned capacities without copying; built-in constructors must instead reserve before allocating. The value precedes its accumulating lease on every error path.
    pub fn retain_external_value(
        &self,
        value: Value,
    ) -> Result<Produced<Value>, ValueRetentionError> {
        let mut output = Produced {
            value: crate::types::OwnedValue::new(value),
            memory: self.empty_reservation(),
        };
        self.check()?;
        if let Some(budget) = self.budget {
            let memory = output
                .memory
                .as_mut()
                .expect("controlled external value owner");
            output.value.visit_retained_payload_with_check(
                budget,
                || self.check_cancellation(),
                |bytes| memory.grow(bytes),
            )?;
        }
        self.check()?;
        Ok(output.into_value())
    }

    pub fn copy_value(&self, value: &Value) -> Result<Produced<Value>, ValueRetentionError> {
        self.check()?;
        let result = value.copy_with_control(self)?.into_owned_value();
        self.check()?;
        Ok(result.into_value())
    }

    pub fn copy_text(&self, text: &str) -> Result<Produced<String>, ValueRetentionError> {
        self.check()?;
        let mut output = ProductionString::new(*self);
        // The chunk writer admits its own destination. Preallocate only
        // when multiple chunks would otherwise grow the same buffer.
        if text.len() <= ProductionString::CHUNK_BYTES {
            output.push_str_chunk(text)?;
        } else {
            output.reserve(text.len())?;
            output.push_str(text)?;
        }
        output.finish()
    }

    pub fn format(
        &self,
        arguments: std::fmt::Arguments<'_>,
    ) -> Result<Produced<String>, ValueRetentionError> {
        use std::fmt::Write;
        self.check()?;
        let mut output = ProductionString::new(*self);
        let formatted = output.write_fmt(arguments);
        let result = output.finish()?;
        assert!(
            formatted.is_ok(),
            "formatter failed without a production error"
        );
        Ok(result)
    }

    fn assert_owner(&self, memory: Option<&MemoryReservation>) {
        match (self.budget, memory) {
            (Some(budget), Some(memory)) => assert!(
                budget.shares_allowance(memory.budget()),
                "different production allowance"
            ),
            (None, None) => {}
            _ => panic!("controlled and uncontrolled production ownership must not be mixed"),
        }
    }
}

/// A produced value with its existing controlled lease, or an explicit ordinary result. There is no mutable dereference or generic map operation that could replace it with newly allocated, unadmitted payloads.
#[derive(Debug)]
pub struct Produced<T> {
    value: T,
    memory: Option<MemoryReservation>,
}

impl<T> Produced<T> {
    pub fn reserved_bytes(&self) -> usize {
        self.memory.as_ref().map_or(0, MemoryReservation::bytes)
    }

    /// Whether the value holds a reservation, including a zero-byte lease.
    pub fn is_controlled(&self) -> bool {
        self.memory.is_some()
    }

    /// Whether this immutable value already retains the requested allowance.
    pub fn is_retained_by(&self, memory: &MemoryBudget) -> bool {
        self.memory
            .as_ref()
            .is_some_and(|reservation| reservation.budget().shares_allowance(memory))
    }

    /// Share an immutable result and its existing lease. The shared payload is admitted before allocation; reference-count bookkeeping is outside the payload allowance.
    pub fn into_shared(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<std::sync::Arc<Self>, ValueRetentionError> {
        let header = control.prepare_shared_header(self.memory.as_ref(), size_of::<Self>())?;
        let (value, memory) = self.into_parts();
        Ok(std::sync::Arc::new(
            control.finish(value, control.combine(memory, header))?,
        ))
    }

    /// Transfer the explicit value/lease pair to its next allocation owner. The caller must retain the lease until those allocations are freed or handed off under a documented legacy API boundary.
    pub fn into_parts(self) -> (T, Option<MemoryReservation>) {
        (self.value, self.memory)
    }

    /// Extract an ordinary result. A controlled result is returned unchanged instead of silently releasing its lease.
    pub fn into_uncontrolled(self) -> Result<T, Self> {
        if self.memory.is_some() {
            return Err(self);
        }
        Ok(self.value)
    }

    /// Preserve a controlled result in the existing budgeted carrier. An ordinary result is returned unchanged instead of being retroactively charged.
    pub fn into_budgeted(self) -> Result<Budgeted<T>, Self> {
        let Some(memory) = self.memory else {
            return Err(self);
        };
        Ok(Budgeted::new(self.value, memory))
    }
}

impl Produced<String> {
    /// Freeze an immutable string. An exact buffer transfers its existing allocation. A growing producer can leave spare capacity, in which case both buffers must fit until the replacement is complete.
    pub fn into_boxed_str(
        self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Box<str>>, ValueRetentionError> {
        control.check()?;
        control.assert_owner(self.memory.as_ref());
        if self.memory.is_none() || self.value.len() == self.value.capacity() {
            return control.finish(self.value.into_boxed_str(), self.memory);
        }
        let (copy, memory) = control.copy_text(&self.value)?.into_parts();
        drop(self);
        control.finish(copy.into_boxed_str(), memory)
    }
}

impl<T: Copy> Produced<Vec<T>> {
    /// Mutate fixed-length scratch slots without changing capacity or introducing owned payloads. The Copy bound excludes allocation-owning values and the slice cannot grow the admitted container.
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.value.as_mut_slice()
    }
}

impl<T> From<Budgeted<T>> for Produced<T> {
    fn from(value: Budgeted<T>) -> Self {
        let (value, memory) = value.into_parts();
        Self {
            value,
            memory: Some(memory),
        }
    }
}

impl<T> std::ops::Deref for Produced<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: PartialEq> PartialEq for Produced<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T: Eq> Eq for Produced<T> {}
impl<T: Ord> PartialOrd for Produced<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<T: Ord> Ord for Produced<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.value.cmp(&other.value)
    }
}
impl std::borrow::Borrow<str> for Produced<String> {
    fn borrow(&self) -> &str {
        &self.value
    }
}
impl std::borrow::Borrow<String> for Produced<String> {
    fn borrow(&self) -> &String {
        &self.value
    }
}

#[cfg(test)]
mod tests;
