//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` SQL arrays with explicit dimension lower bounds.

use super::Value;

mod assignment;
mod comparison;
mod elements;
mod production;
mod shape;
pub use assignment::ArrayAssignmentError;
pub use elements::{ArrayTraversalError, BudgetedArrayElements, ControlledArrayElements};

const MAX_DIMENSIONS: usize = 6;
const MAX_ELEMENTS: usize = 134_217_727;

#[derive(Debug, Clone, Eq)]
pub struct ArrayValue {
    storage: Box<ArrayStorage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ArrayStorage {
    elements: Vec<Value>,
    dimensions: Vec<usize>,
    lower_bounds: Vec<i32>,
    element_type_oid: Option<u32>,
}

impl PartialEq for ArrayValue {
    fn eq(&self, other: &Self) -> bool {
        self.storage.elements == other.storage.elements
            && self.storage.dimensions == other.storage.dimensions
            && self.storage.lower_bounds == other.storage.lower_bounds
    }
}

impl ArrayValue {
    /// Largest rank accepted by the row-major constructor.
    pub const MAX_DIMENSIONS: usize = MAX_DIMENSIONS;

    pub fn try_new(elements: Vec<Value>) -> Option<Self> {
        let control = crate::memory::ProductionControl::uncontrolled();
        Self::try_new_with_control(control.finish(elements, None).ok()?, &control)
            .ok()??
            .into_uncontrolled()
            .ok()
    }

    /// Explicit bounds determine the rank, preserving array-valued scalar leaves and a one-dimensional empty array, including the zero-based empty legacy-vector shape.
    pub fn with_lower_bounds(elements: Vec<Value>, lower_bounds: Vec<i32>) -> Option<Self> {
        let control = crate::memory::ProductionControl::uncontrolled();
        Self::with_lower_bounds_with_control(
            control.finish(elements, None).ok()?,
            control.finish(lower_bounds, None).ok()?,
            &control,
        )
        .ok()??
        .into_uncontrolled()
        .ok()
    }

    pub(super) fn decoded_shape_budgeted(
        elements: &[Value],
        bound_count: usize,
        memory: &crate::memory::MemoryBudget,
        cancellation: &crate::CancellationToken,
    ) -> Result<Option<crate::memory::Budgeted<Vec<usize>>>, super::ValueRetentionError> {
        shape::budgeted(elements, Some(bound_count), memory, cancellation)
    }

    pub(in crate::types) async fn decoded_shape_with_work<W: crate::types::work::Work>(
        elements: &[Value],
        bound_count: usize,
        control: &crate::memory::ProductionControl<'_>,
        work: &mut W,
    ) -> Result<Option<crate::memory::Produced<Vec<usize>>>, W::Error> {
        shape::produced_with_work(elements, Some(bound_count), control, work).await
    }

    pub(in crate::types) async fn normalize_decoded_with_work<W: crate::types::work::Work>(
        elements: &mut [Value],
        rank: usize,
        memory: &mut Option<crate::memory::MemoryReservation>,
        control: &crate::memory::ProductionControl<'_>,
        work: &mut W,
    ) -> Result<(), W::Error> {
        production::normalize_with_work(elements, rank, memory, control, work).await
    }

    /// Reserve this exact boxed layout before consuming validated decoded buffers.
    pub(super) const fn decoded_header_bytes() -> usize {
        size_of::<ArrayStorage>()
    }

    /// Consume the values and dimensions validated by this owner, preserving their existing buffers.
    pub(super) fn from_decoded_parts(
        mut elements: Vec<Value>,
        dimensions: Vec<usize>,
        lower_bounds: Vec<i32>,
    ) -> Self {
        debug_assert_eq!(dimensions.len(), lower_bounds.len());
        normalize_nested_arrays(&mut elements, dimensions.len());
        Self {
            storage: Box::new(ArrayStorage {
                elements,
                dimensions,
                lower_bounds,
                element_type_oid: None,
            }),
        }
    }

    pub fn elements(&self) -> &[Value] {
        &self.storage.elements
    }

    pub(in crate::types) fn retirement_values(&mut self) -> &mut Vec<Value> {
        &mut self.storage.elements
    }

    /// Optional SQL element identity retained independently of native element equality. SQL owns admission and interpretation; Core copies this metadata without resolving a catalog.
    pub fn element_type_oid(&self) -> Option<u32> {
        self.storage.element_type_oid
    }

    /// Attach the already admitted SQL identity without changing elements, dimensions or bounds.
    pub fn with_element_type_oid(mut self, oid: Option<u32>) -> Self {
        self.storage.element_type_oid = oid;
        self
    }

    /// Preserve the validated shape and already normalized elements of an existing array. The copying owner reserves these buffers and the boxed header before transferring them here.
    pub(super) fn from_copied_parts(
        elements: Vec<Value>,
        dimensions: Vec<usize>,
        lower_bounds: Vec<i32>,
    ) -> Self {
        debug_assert_eq!(dimensions.len(), lower_bounds.len());
        Self {
            storage: Box::new(ArrayStorage {
                elements,
                dimensions,
                lower_bounds,
                element_type_oid: None,
            }),
        }
    }

    pub fn into_elements(self) -> Vec<Value> {
        self.storage.elements
    }

    pub fn lower_bounds(&self) -> &[i32] {
        &self.storage.lower_bounds
    }

    pub fn dimensions(&self) -> &[usize] {
        &self.storage.dimensions
    }

    pub fn lower_bound(&self, dimension: usize) -> Option<i32> {
        self.storage.lower_bounds.get(dimension).copied()
    }

    pub fn upper_bound(&self, dimension: usize) -> Option<i64> {
        let lower = i64::from(self.lower_bound(dimension)?);
        let length = i64::try_from(*self.storage.dimensions.get(dimension)?).ok()?;
        lower.checked_add(length)?.checked_sub(1)
    }

    /// The element at one subscript per dimension, with each dimension's lower bound; `None` outside the bounds or for a subscript count other than the array's dimension count.
    pub fn element_at(&self, subscripts: &[i32]) -> Option<&Value> {
        if subscripts.len() != self.storage.dimensions.len() {
            return None;
        }
        let mut level = self.storage.elements.as_slice();
        let mut element = None;
        for (dimension, subscript) in subscripts.iter().enumerate() {
            let offset = i64::from(*subscript) - i64::from(self.lower_bound(dimension)?);
            let value = level.get(usize::try_from(offset).ok()?)?;
            element = Some(value);
            if dimension + 1 < subscripts.len() {
                let Value::List(inner) = value else {
                    return None;
                };
                level = inner;
            }
        }
        element
    }

    pub fn with_elements(&self, elements: Vec<Value>) -> Option<Self> {
        Self::with_lower_bounds(elements, self.storage.lower_bounds.clone())
    }

    /// Heap bytes used by the boxed array headers. Element buffers are accounted for by callers together with their recursively retained values.
    pub fn retained_header_bytes(&self) -> usize {
        Self::decoded_header_bytes()
    }

    pub(super) fn retained_buffer_bytes(&self) -> Result<usize, crate::memory::MemoryError> {
        let buffers = [
            (self.storage.elements.capacity(), size_of::<Value>()),
            (self.storage.dimensions.capacity(), size_of::<usize>()),
            (self.storage.lower_bounds.capacity(), size_of::<i32>()),
        ];
        buffers
            .into_iter()
            .try_fold(self.retained_header_bytes(), |bytes, (capacity, width)| {
                capacity
                    .checked_mul(width)
                    .and_then(|buffer| bytes.checked_add(buffer))
                    .ok_or(crate::memory::MemoryError::SizeOverflow)
            })
    }
}

fn normalize_nested_arrays(elements: &mut [Value], rank: usize) {
    production::normalize(
        elements,
        rank,
        &mut None,
        &crate::memory::ProductionControl::uncontrolled(),
    )
    .expect("ordinary array normalization");
}

impl serde::Serialize for ArrayValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(serde::Serialize)]
        struct EncodedArray<'a> {
            elements: &'a [Value],
            lower_bounds: &'a [i32],
            #[serde(skip_serializing_if = "Option::is_none")]
            element_type_oid: Option<u32>,
        }

        EncodedArray {
            elements: &self.storage.elements,
            lower_bounds: &self.storage.lower_bounds,
            element_type_oid: self.element_type_oid(),
        }
        .serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for ArrayValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct EncodedArray {
            elements: Vec<Value>,
            lower_bounds: Vec<i32>,
            #[serde(default)]
            element_type_oid: Option<u32>,
        }

        let encoded = EncodedArray::deserialize(deserializer)?;
        Self::with_lower_bounds(encoded.elements, encoded.lower_bounds)
            .map(|value| value.with_element_type_oid(encoded.element_type_oid))
            .ok_or_else(|| serde::de::Error::custom("invalid PostgreSQL array dimensions"))
    }
}

impl crate::memory::ObserveAllocations for ArrayValue {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut crate::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), crate::ValueRetentionError> {
        observer.allocation(size_of::<ArrayStorage>(), size_of::<ArrayStorage>())?;
        let ArrayStorage {
            elements,
            dimensions,
            lower_bounds,
            element_type_oid: _,
        } = self.storage.as_ref();
        observer.child(elements)?;
        observer.child(dimensions)?;
        observer.child(lower_bounds)?;
        Ok(())
    }
}
