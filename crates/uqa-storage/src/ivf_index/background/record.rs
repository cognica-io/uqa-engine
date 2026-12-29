//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A legacy centroid consists solely of little-endian binary32 values.
//! The version byte followed by four binary64 or u64 accumulators gives
//! a tagged record a length distinct from any legacy vector.

use super::IVFCellMoments;
use crate::mvcc::{VersionError, VersionResult};
use uqa_core::memory::BudgetedVec;

const FORMAT: u8 = 1;
const WORD: usize = size_of::<u64>();
const HEADER: usize = 1 + 4 * WORD;

impl IVFCellMoments {
    fn header(self) -> [u8; HEADER] {
        let mut bytes = [0; HEADER];
        bytes[0] = FORMAT;
        for (dst, src) in bytes[1..].chunks_exact_mut(WORD).zip([
            self.count.to_le_bytes(),
            self.nonzero.to_le_bytes(),
            self.projection.to_le_bytes(),
            self.squared.to_le_bytes(),
        ]) {
            dst.copy_from_slice(&src);
        }
        bytes
    }

    /// Prepend the cell to the provider's canonical little-endian vector encoding.
    pub fn encode(self, mut vector: Vec<u8>) -> Vec<u8> {
        vector.reserve_exact(HEADER);
        let end = vector.len();
        vector.resize(end + HEADER, 0);
        vector.copy_within(..end, HEADER);
        vector[..HEADER].copy_from_slice(&self.header());
        vector
    }

    /// Bytes retained by a provider before handing a complete centroid to the batch.
    pub fn record_bytes(vector: &[f32]) -> Result<usize, uqa_core::memory::MemoryError> {
        std::mem::size_of_val(vector)
            .checked_add(HEADER)
            .ok_or(uqa_core::memory::MemoryError::SizeOverflow)
    }

    pub fn write_header(self, out: &mut BudgetedVec<u8>) -> VersionResult<()> {
        out.extend_from_slice(&self.header())?;
        Ok(())
    }

    /// Decode the cell without copying the centroid. Legacy values have no cell
    /// statistics and can be rebuilt from their original assignments.
    pub fn decode(bytes: &[u8]) -> VersionResult<(Option<Self>, &[u8])> {
        let invalid = || VersionError::InvalidEncoding("invalid IVF centroid record");
        if bytes.is_empty() {
            return Err(invalid());
        }
        if bytes.len().is_multiple_of(size_of::<f32>()) {
            return Ok((None, bytes));
        }
        let (header, coordinates) = bytes.split_first_chunk::<HEADER>().ok_or_else(invalid)?;
        if header[0] != FORMAT
            || coordinates.is_empty()
            || !coordinates.len().is_multiple_of(size_of::<f32>())
        {
            return Err(invalid());
        }
        let [count, nonzero, projection, squared] = header[1..].as_chunks::<WORD>().0 else {
            return Err(invalid());
        };
        let cell = Self {
            count: u64::from_le_bytes(*count),
            nonzero: u64::from_le_bytes(*nonzero),
            projection: f64::from_le_bytes(*projection),
            squared: f64::from_le_bytes(*squared),
        };
        if cell.nonzero > cell.count
            || !cell.projection.is_finite()
            || !cell.squared.is_finite()
            || (cell.nonzero == 0 && (cell.projection != 0.0 || cell.squared != 0.0))
        {
            return Err(invalid());
        }
        Ok((Some(cell), coordinates))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn centroid_statistics_distinguish_legacy_coordinates_and_validate_cell_counts() {
        let raw = [-1.25_f32, 0.5]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(IVFCellMoments::decode(&raw).unwrap(), (None, &raw[..]));
        let cell = IVFCellMoments {
            count: 5,
            nonzero: 3,
            projection: -0.25,
            squared: 0.125,
        };
        let mut bytes = cell.encode(raw.clone());
        assert_eq!(
            IVFCellMoments::decode(&bytes).unwrap(),
            (Some(cell), &raw[..])
        );
        bytes[0] = FORMAT.wrapping_add(1);
        assert!(IVFCellMoments::decode(&bytes).is_err());
        for incorrect in [
            IVFCellMoments { nonzero: 6, ..cell },
            IVFCellMoments {
                squared: f64::NAN,
                ..cell
            },
            IVFCellMoments {
                projection: f64::INFINITY,
                ..cell
            },
        ] {
            assert!(IVFCellMoments::decode(&incorrect.encode(raw.clone())).is_err());
        }
    }
}
