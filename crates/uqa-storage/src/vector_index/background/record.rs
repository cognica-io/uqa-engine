//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The record stores a count followed by one binary64 coordinate per dimension.
//! An empty population needs only its count. Its field guard fences structural
//! changes while disjoint document edits retain additive MVCC semantics.

use super::{SharedUnitSum, UnitVectorSum};
use crate::{
    mvcc::{VersionError, VersionResult},
    read_control::StorageReadControl,
    StorageBackendResult,
};
use uqa_core::memory::BudgetedVec;

impl SharedUnitSum {
    pub(in crate::vector_index) fn value(&self) -> &UnitVectorSum {
        static EMPTY: UnitVectorSum = UnitVectorSum {
            coordinates: Vec::new(),
            count: 0,
        };
        self.0.as_ref().map_or(&EMPTY, |root| &root.value)
    }
    pub(super) fn check_dimensions(&self, dimensions: u32) -> StorageBackendResult<()> {
        let sum = self.value();
        if sum.count != 0 && sum.coordinates.len() != dimensions as usize {
            return Err(
                VersionError::InvalidEncoding("incorrect vector summary dimensions")
                    .into_storage_error(),
            );
        }
        Ok(())
    }

    /// Decode the same compact payload for all durable vector owners.
    pub fn decode(bytes: &[u8], control: &StorageReadControl) -> VersionResult<Self> {
        control.check()?;
        let (count, data) = bytes
            .split_first_chunk::<8>()
            .ok_or(VersionError::InvalidEncoding("truncated vector summary"))?;
        let count = u64::from_be_bytes(*count);
        let (coordinates, tail) = data.as_chunks::<8>();
        if !tail.is_empty() || coordinates.is_empty() != (count == 0) {
            return Err(VersionError::InvalidEncoding(
                "incorrect vector summary length",
            ));
        }
        let mut result = Self::default();
        if count != 0 {
            let dimensions = u32::try_from(coordinates.len())
                .map_err(|_| VersionError::InvalidEncoding("too many vector summary dimensions"))?;
            let sum = result.edit(dimensions, control.memory())?;
            sum.count = count;
            sum.coordinates.reserve_exact(coordinates.len());
            for &bytes in coordinates {
                let value = f64::from_be_bytes(bytes);
                if !value.is_finite() {
                    return Err(VersionError::InvalidEncoding("nonfinite vector summary"));
                }
                sum.coordinates.push(value);
            }
        }
        control.check()?;
        Ok(result)
    }

    /// Encode the count and its corresponding coordinates as one record.
    pub fn encode(&self, control: &StorageReadControl) -> VersionResult<BudgetedVec<u8>> {
        self.encode_range(0..self.value().coordinates.len(), control)
    }

    /// Number of retained coordinates. A persisted empty population has no coordinates.
    pub fn dimensions(&self) -> usize {
        self.value().coordinates.len()
    }

    /// Store independent coordinate ranges with the same population, so an
    /// additive write never needs several copies of a field-width record.
    pub fn encode_range(
        &self,
        range: std::ops::Range<usize>,
        control: &StorageReadControl,
    ) -> VersionResult<BudgetedVec<u8>> {
        control.check()?;
        let value = self.value();
        let mut data = BudgetedVec::new(control.memory());
        data.extend_from_slice(&value.count.to_be_bytes())?;
        if value.count > 0 {
            let values = value
                .coordinates
                .get(range)
                .filter(|part| !part.is_empty())
                .ok_or(VersionError::InvalidEncoding(
                    "invalid vector summary range",
                ))?;
            data.reserve(std::mem::size_of_val(values))?;
            for x in values {
                data.extend_from_slice(&x.to_be_bytes())?;
            }
        }
        control.check()?;
        Ok(data)
    }

    /// Reassemble consecutive persisted components under a single read allowance.
    pub fn append_part(
        &mut self,
        part: &Self,
        dimensions: u32,
        range: std::ops::Range<usize>,
        control: &StorageReadControl,
    ) -> VersionResult<()> {
        control.check()?;
        let value = part.value();
        let current = self.value();
        if range.end > dimensions as usize
            || range.is_empty()
            || (range.start != 0 && current.count != value.count)
            || (value.count != 0
                && (current.coordinates.len() != range.start
                    || value.coordinates.len() != range.len()))
        {
            return Err(VersionError::InvalidEncoding(
                "inconsistent vector summary parts",
            ));
        }
        if value.count != 0 {
            if range.start == 0 {
                let result = self.edit(dimensions, control.memory())?;
                result.count = value.count;
                result.coordinates.reserve_exact(dimensions as usize);
            }
            let root = self.0.as_mut().and_then(std::sync::Arc::get_mut).ok_or(
                VersionError::InvalidEncoding("shared vector summary construction"),
            )?;
            root.value.coordinates.extend_from_slice(&value.coordinates);
        }
        Ok(())
    }

    /// Only concurrent changes to other documents can reach publication.
    /// Canonical ordinal conflicts remain subject to ordinary validation.
    pub(crate) fn merge(before: &Self, after: &Self, latest: &Self) -> VersionResult<Option<Self>> {
        let (a, b, c) = (before.value(), after.value(), latest.value());
        if a.count == c.count && a.coordinates == c.coordinates {
            return Ok(Some(after.clone()));
        }
        let count = i128::from(c.count) + i128::from(b.count) - i128::from(a.count);
        let Ok(count) = u64::try_from(count) else {
            return Ok(None);
        };
        if count == 0 {
            return Ok(Some(Self::default()));
        }
        let source = [latest, after, before]
            .into_iter()
            .filter_map(|s| s.0.as_ref())
            .find(|r| r.value.count != 0)
            .ok_or(VersionError::InvalidEncoding(
                "vector summary has no dimensions",
            ))?;
        let len = source.value.coordinates.len();
        if [a, b, c]
            .iter()
            .any(|s| s.count != 0 && s.coordinates.len() != len)
        {
            return Ok(None);
        }
        let dimensions = u32::try_from(len)
            .map_err(|_| VersionError::InvalidEncoding("too many vector summary dimensions"))?;
        let mut result = Self::default();
        let value = result.edit(dimensions, source.memory.budget())?;
        value.count = count;
        value.coordinates.reserve_exact(len);
        for i in 0..len {
            let component = |s: &UnitVectorSum| if s.count == 0 { 0.0 } else { s.coordinates[i] };
            value
                .coordinates
                .push(component(c) + (component(b) - component(a)));
        }
        Ok(Some(result))
    }
}
