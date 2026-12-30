//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cosine moments of the canonical vector population. A tensor contributes one
//! observation per ordinal. Zero vectors and a zero query have zero cosine.

mod record;
mod spill;
pub(crate) use spill::SpillableUnitSum;
#[cfg(test)]
mod tests;

use super::validate_vector_values_controlled;
use crate::{read_control::StorageReadControl, StorageBackendResult};

/// The uncentered second moment and the model that supplies it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum VectorSecondMoment {
    /// The generation has no directional model.
    Unavailable,
    /// All similarities are known from the summary alone.
    Exact(f64),
    /// Isotropic residuals perpendicular to each assigned IVF centroid.
    IVFDirectional(f64),
}

/// Background over all live vectors, independent of the ANN candidate set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VectorBackgroundMoments {
    pub vector_count: u64,
    pub mean_cosine: f64,
    pub second_moment: VectorSecondMoment,
}

/// The global first moment is independent of centroid training. Compute
/// normalization in f64 so every finite f32 vector, even a subnormal, has
/// a representable sum of squares.
#[derive(Clone, Debug, Default)]
pub struct UnitVectorSum {
    pub(crate) coordinates: Vec<f64>,
    pub(crate) count: u64,
}

pub(crate) fn inverse_norm(vector: &[f32]) -> f64 {
    let squared = vector
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>();
    if squared == 0.0 {
        0.0
    } else {
        squared.sqrt().recip()
    }
}

/// Build summaries once in the catalog's initial upgrade transaction. The
/// marker and all provider records share the same commit or rollback.
pub fn migrate_field_summaries(
    catalog: &dyn crate::CatalogFacade,
    mut restore: impl FnMut(&str, &str, u32) -> StorageBackendResult<()>,
) -> StorageBackendResult<()> {
    const FORMAT_KEY: &str = "vector_background_format";
    const FORMAT: &str = "unit-sums-and-ivf-cells-v1";
    match catalog.get_metadata(FORMAT_KEY)?.as_deref() {
        Some(FORMAT) => return Ok(()),
        Some(_) => {
            return Err(crate::StorageBackendError::Other(
                "unsupported vector background format".into(),
            ))
        }
        None => {}
    }
    for table in catalog.load_tables()? {
        let name = table.relation.qualified_name();
        for vector in &table.vector_fields {
            restore(&name, &vector.field, vector.dimensions)?;
        }
    }
    catalog.set_metadata(FORMAT_KEY, FORMAT)
}

// An exact index already owns its canonical f32 coordinates. While those
// take no more space than a single f64 sum, they are the bounded operands
// of the summary. Projecting them still takes O(dimensions) and no heap.
const DIRECT_TERMS: usize = size_of::<f64>() / size_of::<f32>();

impl UnitVectorSum {
    pub(super) fn materialized(population: u128) -> bool {
        population > DIRECT_TERMS as u128
    }

    pub(super) fn exact_moments<'a>(
        &self,
        vectors: impl Iterator<Item = &'a [f32]>,
        dimensions: u32,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<VectorBackgroundMoments>> {
        if self.count != 0 {
            return self.moments(dimensions, query, control);
        }
        control.check()?;
        let mut terms = [(&[][..], 0.0); DIRECT_TERMS];
        let mut count = 0;
        for vector in vectors {
            terms[count] = (vector, inverse_norm(vector));
            count += 1;
        }
        let coordinates = (0..dimensions as usize).map(|i| {
            terms[..count]
                .iter()
                .map(|(v, scale)| f64::from(v[i]) * scale)
                .sum()
        });
        Self::project(count as u64, coordinates, dimensions, query, control)
    }

    pub(crate) fn bytes(&self) -> usize {
        self.coordinates.capacity() * size_of::<f64>()
    }

    /// Account for one validated canonical vector.
    pub fn insert(&mut self, vector: &[f32]) {
        if self.count == 0 {
            self.coordinates.resize(vector.len(), 0.0);
        }
        self.count += 1;
        Self::accumulate(&mut self.coordinates, vector, inverse_norm(vector));
    }

    /// Reject an invalid persisted count before subtracting an old ordinal.
    pub fn remove_stored(&mut self, vector: &[f32]) -> StorageBackendResult<()> {
        if self.count == 0 || self.coordinates.len() != vector.len() {
            return Err(crate::mvcc::VersionError::InvalidEncoding(
                "vector population is inconsistent with its sum",
            )
            .into_storage_error());
        }
        self.remove(vector);
        Ok(())
    }

    /// Reverse the contribution of a live ordinal before replacing it.
    pub fn remove(&mut self, vector: &[f32]) {
        self.count -= 1;
        if self.count == 0 {
            self.coordinates.fill(0.0);
        } else {
            Self::accumulate(&mut self.coordinates, vector, -inverse_norm(vector));
        }
    }

    fn accumulate(coordinates: &mut [f64], vector: &[f32], scale: f64) {
        for (sum, &coordinate) in coordinates.iter_mut().zip(vector) {
            *sum += f64::from(coordinate) * scale;
        }
    }

    /// Evaluate the first moment without reading any vector ordinals.
    pub fn moments(
        &self,
        dimensions: u32,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<VectorBackgroundMoments>> {
        Self::project(
            self.count,
            self.coordinates.iter().copied(),
            dimensions,
            query,
            control,
        )
    }

    fn project(
        count: u64,
        coordinates: impl Iterator<Item = f64>,
        dimensions: u32,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<VectorBackgroundMoments>> {
        control.check()?;
        validate_vector_values_controlled(dimensions, query, Some(control))?;
        if count == 0 {
            return Ok(None);
        }
        let scale = inverse_norm(query);
        let dot: f64 = query
            .iter()
            .zip(coordinates)
            .map(|(&q, sum)| f64::from(q) * sum)
            .sum();
        let mean_cosine = (dot * scale / count as f64).clamp(-1.0, 1.0);
        let second_moment = if count == 1 || scale == 0.0 {
            VectorSecondMoment::Exact(mean_cosine * mean_cosine)
        } else {
            VectorSecondMoment::Unavailable
        };
        control.check()?;
        Ok(Some(VectorBackgroundMoments {
            vector_count: count,
            mean_cosine,
            second_moment,
        }))
    }
}

/// Immutable vector generations share their summary. A mutation pays for the
/// coordinates once when it detaches from an older reader or allowance.
#[derive(Clone, Debug, Default)]
pub struct SharedUnitSum(Option<std::sync::Arc<OwnedSum>>);

#[derive(Debug)]
struct OwnedSum {
    value: UnitVectorSum,
    memory: uqa_core::memory::MemoryReservation,
}

impl SharedUnitSum {
    pub(super) fn from_terms<'a>(
        vectors: impl Iterator<Item = &'a [f32]>,
        dimensions: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mut result = Self::default();
        for vector in vectors {
            control.check()?;
            result.edit(dimensions, control.memory())?.insert(vector);
        }
        Ok(result)
    }

    pub(crate) fn copy_from(
        sum: &UnitVectorSum,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mut result = Self::default();
        if sum.count != 0 {
            let dimensions = u32::try_from(sum.coordinates.len())
                .map_err(|_| uqa_core::memory::MemoryError::SizeOverflow)?;
            *result.edit(dimensions, control.memory())? = sum.clone();
        }
        Ok(result)
    }

    /// Detach the coordinates for the next mutation on this allowance.
    pub fn edit(
        &mut self,
        dimensions: u32,
        memory: &uqa_core::memory::MemoryBudget,
    ) -> StorageBackendResult<&mut UnitVectorSum> {
        use std::sync::Arc;
        use uqa_core::memory::MemoryError;
        self.check_dimensions(dimensions)?;
        if !self.0.as_mut().is_some_and(|root| {
            root.memory.budget().shares_allowance(memory) && Arc::get_mut(root).is_some()
        }) {
            let bytes = (dimensions as usize)
                .checked_mul(size_of::<f64>())
                .and_then(|n| n.checked_add(size_of::<OwnedSum>()))
                .ok_or(MemoryError::SizeOverflow)?;
            let lease = memory.reserve(bytes)?;
            let value = self
                .0
                .as_ref()
                .map(|root| root.value.clone())
                .unwrap_or_default();
            self.0 = Some(Arc::new(OwnedSum {
                value,
                memory: lease,
            }));
        }
        let root = self
            .0
            .as_mut()
            .and_then(Arc::get_mut)
            .expect("the successor is private");
        Ok(&mut root.value)
    }

    pub fn moments(
        &self,
        dimensions: u32,
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<VectorBackgroundMoments>> {
        self.check_dimensions(dimensions)?;
        self.value().moments(dimensions, query, control)
    }
}

/// Materialize only the sparse changes to an already-retained population.
/// Capturing a selection never reads coordinates. Once evaluated, all queries
/// share the sum on this precise immutable selection.
#[derive(Default)]
pub(crate) struct SelectedUnitSum(std::sync::OnceLock<SharedUnitSum>);

impl SelectedUnitSum {
    pub(crate) fn read<'a>(
        &self,
        dimensions: u32,
        base: Option<&dyn super::VectorRead>,
        selected: impl Iterator<Item = (uqa_core::DocId, Option<&'a dyn super::VectorRead>)>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<SharedUnitSum> {
        control.check()?;
        if let Some(sum) = self.0.get() {
            return Ok(sum.clone());
        }
        let mut sum = base
            .map(|source| source.unit_vector_sum(control))
            .transpose()?
            .unwrap_or_default();
        for (document, replacement) in selected {
            control.check()?;
            for (source, add) in [(base, false), (replacement, true)] {
                let Some(source) = source else { continue };
                let count = source.document_vector_count(document, control)?;
                for ordinal in 0..count {
                    control.check()?;
                    let ordinal = u32::try_from(ordinal).map_err(|_| {
                        crate::mvcc::VersionError::InvalidEncoding("invalid selection ordinal")
                            .into_storage_error()
                    })?;
                    let vector =
                        source
                            .read_vector(document, ordinal, control)?
                            .ok_or_else(|| {
                                crate::mvcc::VersionError::InvalidEncoding(
                                    "missing selected ordinal",
                                )
                                .into_storage_error()
                            })?;
                    let value = sum.edit(dimensions, control.memory())?;
                    if add {
                        value.insert(&vector);
                    } else {
                        value.remove_stored(&vector)?;
                    }
                }
            }
        }
        control.check()?;
        Ok(self.0.get_or_init(|| sum).clone())
    }
}
