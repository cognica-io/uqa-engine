//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Byte extents owned by the database's shared lock coordinator.

use super::RowLockManager;
use std::ops::Range;
use uqa_sql::SQLError;
use uqa_storage::numa::{NUMAError, NUMATopology};

pub(crate) struct RegionPlacement {
    pub(crate) name: &'static str,
    /// One bucket per configured node, followed by unassigned pages.
    pub(crate) bytes: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedMemoryRegion {
    pub(crate) name: &'static str,
    pub(crate) bytes: Range<u64>,
}

#[derive(Debug, Default)]
pub(crate) struct SharedMemoryLayout {
    pub(crate) mapped: u64,
    pub(crate) allocated: u64,
    pub(crate) named: Vec<SharedMemoryRegion>,
}

impl SharedMemoryLayout {
    /// Only the mapped prefix is shared memory. A larger claim table continues with positioned file I/O.
    #[cfg(any(test, windows, all(unix, not(target_os = "emscripten"))))]
    pub(super) fn from_mapping(
        mapped: u64,
        allocated: u64,
        regions: impl IntoIterator<Item = SharedMemoryRegion>,
    ) -> Self {
        let allocated = allocated.min(mapped);
        let named = regions
            .into_iter()
            .filter_map(|mut region| {
                region.bytes.end = region.bytes.end.min(allocated);
                (!region.bytes.is_empty()).then_some(region)
            })
            .collect();
        Self {
            mapped,
            allocated,
            named,
        }
    }

    pub(crate) fn anonymous_bytes(&self) -> u64 {
        self.allocated
            - self
                .named
                .iter()
                .map(|region| region.bytes.end - region.bytes.start)
                .sum::<u64>()
    }
}

impl RowLockManager {
    pub(crate) fn shared_memory_layout(&self) -> Result<SharedMemoryLayout, SQLError> {
        self.coordinator()?.map_or_else(
            || Ok(SharedMemoryLayout::default()),
            |coordinator| {
                coordinator
                    .shared_memory_layout()
                    .map_err(SQLError::Internal)
            },
        )
    }

    pub(crate) fn shared_memory_placement(
        &self,
        check: &dyn Fn() -> Result<(), uqa_core::QueryCancelled>,
    ) -> Result<Vec<RegionPlacement>, SQLError> {
        check()?;
        let topology = NUMATopology::detect().map_err(numa_error)?;
        self.coordinator()?.map_or_else(
            || Ok(Vec::new()),
            |coordinator| coordinator.shared_memory_placement(&topology, check),
        )
    }
}

pub(super) fn numa_error(error: NUMAError) -> SQLError {
    match error {
        NUMAError::Cancelled(reason) => SQLError::Cancelled(reason),
        error => SQLError::Routine {
            sqlstate: "XX000".into(),
            message: error.to_string(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{SharedMemoryLayout, SharedMemoryRegion};

    #[test]
    fn allocation_accounting_stops_at_the_mapped_and_allocated_extents() {
        let regions = [
            SharedMemoryRegion {
                name: "first",
                bytes: 8..16,
            },
            SharedMemoryRegion {
                name: "second",
                bytes: 24..80,
            },
        ];
        for (mapped, allocated, end, named, anonymous) in [
            (0, 80, 0, 0, 0),
            (4, 80, 4, 0, 4),
            (32, 80, 32, 2, 16),
            (96, 28, 28, 2, 16),
        ] {
            let layout = SharedMemoryLayout::from_mapping(mapped, allocated, regions.clone());
            assert_eq!(layout.mapped, mapped);
            assert_eq!(layout.allocated, end);
            assert_eq!(layout.named.len(), named);
            assert_eq!(layout.anonymous_bytes(), anonymous);
            assert!(layout.named.iter().all(|r| r.bytes.end <= end));
        }
    }
}
