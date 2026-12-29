//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cell statistics belong to the centroids and assignments of one IVF generation.

use crate::{
    read_control::StorageReadControl,
    vector_index::{inverse_norm, UnitVectorSum, VectorBackgroundMoments, VectorSecondMoment},
    StorageBackendResult,
};
use uqa_core::memory::MemoryError;

/// Along the unit centroid, retain A = sum(a), B = sum(a²) and the cell population.
/// A zero vector occupies an ordinal but contributes no residual energy.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct IVFCellMoments {
    projection: f64,
    squared: f64,
    count: u64,
    nonzero: u64,
}

#[derive(Clone, Default)]
pub(super) struct Background {
    pub(super) sum: UnitVectorSum,
    pub(super) cells: Vec<IVFCellMoments>,
}

fn dot(left: &[f32], right: &[f32]) -> f64 {
    left.iter()
        .zip(right)
        .map(|(&a, &b)| f64::from(a) * f64::from(b))
        .sum()
}

impl Background {
    pub(super) fn bytes(dimensions: u32, cells: usize) -> Result<usize, MemoryError> {
        cells
            .checked_mul(size_of::<IVFCellMoments>())
            .and_then(|bytes| {
                bytes.checked_add((dimensions as usize).checked_mul(size_of::<f64>())?)
            })
            .ok_or(MemoryError::SizeOverflow)
    }

    pub(super) fn new(cells: usize) -> Self {
        Self {
            sum: UnitVectorSum::default(),
            cells: vec![IVFCellMoments::default(); cells],
        }
    }

    pub(super) fn clone_for(&self, assigned: usize) -> Self {
        Self {
            sum: self.sum.clone(),
            cells: self.cells[..assigned].to_vec(),
        }
    }

    pub(super) fn untrain(&mut self) {
        self.cells = Vec::new();
    }

    pub(super) fn insert(&mut self, raw: &[f32], id: Option<usize>, centroids: &[Vec<f32>]) {
        self.sum.insert(raw);
        self.update_cell(raw, id, centroids, true);
    }

    pub(super) fn remove(&mut self, raw: &[f32], id: Option<usize>, centroids: &[Vec<f32>]) {
        self.sum.remove(raw);
        self.update_cell(raw, id, centroids, false);
    }

    fn update_cell(
        &mut self,
        raw: &[f32],
        id: Option<usize>,
        centroids: &[Vec<f32>],
        insert: bool,
    ) {
        let Some(id) = id else { return };
        let cell = &mut self.cells[id];
        let advance = |count: u64| if insert { count + 1 } else { count - 1 };
        cell.count = advance(cell.count);
        let scale = inverse_norm(raw);
        if scale != 0.0 {
            cell.nonzero = advance(cell.nonzero);
            if cell.nonzero == 0 {
                cell.projection = 0.0;
                cell.squared = 0.0;
            } else {
                let projection = dot(raw, &centroids[id]) * scale * inverse_norm(&centroids[id]);
                let change = if insert { projection } else { -projection };
                cell.projection += change;
                cell.squared += projection * change;
            }
        }
    }

    pub(super) fn moments(
        &self,
        dimensions: u32,
        centroids: &[Vec<f32>],
        query: &[f32],
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<VectorBackgroundMoments>> {
        let Some(moments) = self.sum.moments(dimensions, query, control)? else {
            return Ok(None);
        };
        if centroids.is_empty() || moments.second_moment != VectorSecondMoment::Unavailable {
            return Ok(Some(moments));
        }

        let mut estimate = IVFDirectionalEstimate::new(query);
        for (cell, centroid) in self.cells.iter().zip(centroids) {
            control.check()?;
            estimate.observe(*cell, centroid)?;
        }
        Ok(Some(estimate.finish(moments)?))
    }
}

mod record;

/// Streaming projection over the stored centroids and cell statistics. The
/// decoded canonical vectors and their assignment lists are not required.
pub struct IVFDirectionalEstimate<'a> {
    query: &'a [f32],
    scale: f64,
    population: u64,
    cells: usize,
    legacy: bool,
    second: f64,
}

impl<'a> IVFDirectionalEstimate<'a> {
    pub fn new(query: &'a [f32]) -> Self {
        Self {
            query,
            scale: inverse_norm(query),
            population: 0,
            second: 0.0,
            cells: 0,
            legacy: false,
        }
    }
    /// Accept one ordinal in canonical centroid order, retaining no value bytes.
    pub fn observe_record(
        &mut self,
        ordinal: usize,
        bytes: &[u8],
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        use crate::mvcc::VersionError;
        control.check()?;
        let (cell, raw) =
            IVFCellMoments::decode(bytes).map_err(VersionError::into_storage_error)?;
        if ordinal != self.cells || (self.cells != 0 && self.legacy != cell.is_none()) {
            return Err(
                VersionError::InvalidEncoding("inconsistent IVF centroid records")
                    .into_storage_error(),
            );
        }
        let dimensions = u32::try_from(self.query.len()).map_err(|_| MemoryError::SizeOverflow)?;
        let centroid = crate::vector_index::decode_vector_bytes(raw, dimensions, control)?;
        if let Some(cell) = cell {
            self.observe(cell, &centroid)?;
        } else {
            self.legacy = true;
            self.cells += 1;
        }
        Ok(())
    }
    fn observe(&mut self, cell: IVFCellMoments, centroid: &[f32]) -> StorageBackendResult<()> {
        use crate::mvcc::VersionError;
        if centroid.len() != self.query.len()
            || centroid.is_empty()
            || centroid.iter().any(|x| !x.is_finite())
        {
            return Err(
                VersionError::InvalidEncoding("invalid IVF centroid for cell statistics")
                    .into_storage_error(),
            );
        }
        self.cells += 1;
        self.population = self
            .population
            .checked_add(cell.count)
            .ok_or(MemoryError::SizeOverflow)?;
        let dimensions = centroid.len();
        let scale = inverse_norm(centroid);
        let energy = cell.nonzero as f64;
        // A zero centroid has no distinguished direction.
        if scale == 0.0 {
            self.second += energy / dimensions as f64;
        } else {
            let cosine = (dot(self.query, centroid) * self.scale * scale).clamp(-1.0, 1.0);
            let squared = cosine * cosine;
            self.second += squared * cell.squared;
            if dimensions > 1 {
                self.second += (1.0 - squared) * (energy - cell.squared) / (dimensions - 1) as f64;
            }
        }
        Ok(())
    }
    pub fn finish(
        self,
        mut moments: VectorBackgroundMoments,
    ) -> StorageBackendResult<VectorBackgroundMoments> {
        if self.legacy || self.cells == 0 {
            return Ok(moments);
        }
        if self.population != moments.vector_count || self.population == 0 {
            return Err(crate::mvcc::VersionError::InvalidEncoding(
                "IVF cells disagree with canonical population",
            )
            .into_storage_error());
        }
        // Assignments can outlive their training population. Bound the residual
        // model using the exact first moment, retaining exact special cases.
        if moments.second_moment == VectorSecondMoment::Unavailable {
            moments.second_moment = VectorSecondMoment::IVFDirectional(
                (self.second / moments.vector_count as f64)
                    .clamp(moments.mean_cosine * moments.mean_cosine, 1.0),
            );
        }
        Ok(moments)
    }
}
