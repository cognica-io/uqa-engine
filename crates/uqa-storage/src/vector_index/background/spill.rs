//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A graph generation can outlive its writer. Large summaries stream to a
//! new immutable encrypted file so readers and pending mutations need not each
//! retain a second full-width coordinate array.

use super::{inverse_norm, SharedUnitSum, UnitVectorSum};
use crate::{
    read_control::StorageReadControl, temporary_file::BlockTemporaryFile, StorageBackendError,
    StorageBackendResult,
};
use std::{
    io::{Read, Write},
    sync::Arc,
};
use uqa_core::memory::{MemoryBudget, MemoryError, MemoryReservation};

const PAGE_BYTES: usize = 1024;
const WIDTH: usize = PAGE_BYTES / size_of::<f64>();
type Pages = BlockTemporaryFile<PAGE_BYTES>;

struct Spilled {
    file: Pages,
    count: u64,
    _memory: MemoryReservation,
}

#[derive(Clone, Default)]
pub(crate) struct SpillableUnitSum {
    resident: SharedUnitSum,
    spilled: Option<Arc<Spilled>>,
}

impl std::fmt::Debug for SpillableUnitSum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpillableUnitSum")
            .field("count", &self.count())
            .finish_non_exhaustive()
    }
}

fn io(error: std::io::Error) -> StorageBackendError {
    StorageBackendError::backend("temporary vector sum", error)
}

impl SpillableUnitSum {
    fn count(&self) -> u64 {
        self.spilled
            .as_ref()
            .map_or_else(|| self.resident.value().count, |root| root.count)
    }

    fn pages(
        &self,
        dimensions: usize,
        control: Option<&StorageReadControl>,
        mut visit: impl FnMut(usize, &mut [f64]) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        let mut reader = self
            .spilled
            .as_ref()
            .map(|r| r.file.reopen())
            .transpose()
            .map_err(io)?;
        for start in (0..dimensions).step_by(WIDTH) {
            if let Some(control) = control {
                control.check()?;
            }
            let length = WIDTH.min(dimensions - start);
            let mut values = [0.0; WIDTH];
            let slice = &mut values[..length];
            if let Some(input) = reader.as_mut() {
                let mut bytes = [0; PAGE_BYTES];
                let page = &mut bytes[..std::mem::size_of_val(slice)];
                input.read_exact(page).map_err(io)?;
                for (dst, src) in slice.iter_mut().zip(page.as_chunks::<8>().0) {
                    *dst = f64::from_be_bytes(*src);
                }
            } else if self.count() != 0 {
                slice.copy_from_slice(&self.resident.value().coordinates[start..start + length]);
            }
            visit(start, slice)?;
        }
        Ok(())
    }

    pub(crate) fn snapshot(
        &self,
        dimensions: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<SharedUnitSum> {
        control.check()?;
        if self.spilled.is_none() {
            return Ok(self.resident.clone());
        }
        let mut result = SharedUnitSum::default();
        let sum = result.edit(dimensions, control.memory())?;
        sum.coordinates.reserve_exact(dimensions as usize);
        sum.count = self.count();
        self.pages(dimensions as usize, Some(control), |_, page| {
            sum.coordinates.extend_from_slice(page);
            Ok(())
        })?;
        Ok(result)
    }

    pub(crate) fn copy_to(
        &self,
        dimensions: u32,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mut next = Self::default();
        if self.count() != 0 {
            if self.spilled.is_some() || !Self::fits(dimensions, control.memory()) {
                next = self.write_pages(
                    dimensions,
                    self.count(),
                    control.memory(),
                    Some(control),
                    |_, _| {},
                )?;
            } else {
                next.resident = SharedUnitSum::copy_from(self.resident.value(), control)?;
            }
        }
        Ok(next)
    }

    fn fits(dimensions: u32, memory: &MemoryBudget) -> bool {
        dimensions as usize <= memory.limit() / 32 / size_of::<f64>()
    }

    fn write_pages(
        &self,
        dimensions: u32,
        count: u64,
        memory: &MemoryBudget,
        control: Option<&StorageReadControl>,
        mut update: impl FnMut(usize, &mut [f64]),
    ) -> StorageBackendResult<Self> {
        let mut file = Pages::new().map_err(io)?;
        let lease = memory.reserve(
            file.retained_bytes()
                .and_then(|n| n.checked_add(size_of::<Spilled>()))
                .ok_or(MemoryError::SizeOverflow)?,
        )?;
        self.pages(dimensions as usize, control, |start, page| {
            update(start, page);
            let mut bytes = [0; PAGE_BYTES];
            for (dst, value) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(page.iter()) {
                *dst = value.to_be_bytes();
            }
            file.write_all(&bytes[..std::mem::size_of_val(page)])
                .map_err(io)
        })?;
        Ok(Self {
            resident: SharedUnitSum::default(),
            spilled: Some(Arc::new(Spilled {
                file,
                count,
                _memory: lease,
            })),
        })
    }

    pub(crate) fn insert(
        &mut self,
        vector: &[f32],
        memory: &MemoryBudget,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<()> {
        self.apply(vector, memory, control, true)
    }
    pub(crate) fn remove(
        &mut self,
        vector: &[f32],
        memory: &MemoryBudget,
        control: Option<&StorageReadControl>,
    ) -> StorageBackendResult<()> {
        self.apply(vector, memory, control, false)
    }
    fn apply(
        &mut self,
        vector: &[f32],
        memory: &MemoryBudget,
        control: Option<&StorageReadControl>,
        insert: bool,
    ) -> StorageBackendResult<()> {
        let dimensions = u32::try_from(vector.len()).map_err(|_| MemoryError::SizeOverflow)?;
        if self.spilled.is_none() && Self::fits(dimensions, memory) {
            let sum = self.resident.edit(dimensions, memory)?;
            if insert {
                sum.insert(vector);
            } else {
                sum.remove_stored(vector)?;
            }
            return Ok(());
        }
        let (count, scale) = if insert {
            (self.count() + 1, inverse_norm(vector))
        } else {
            (
                self.count()
                    .checked_sub(1)
                    .ok_or_else(|| crate::spill_map::invalid("missing vector population"))?,
                -inverse_norm(vector),
            )
        };
        *self = if count == 0 {
            Self::default()
        } else {
            self.write_pages(dimensions, count, memory, control, |start, page| {
                UnitVectorSum::accumulate(page, &vector[start..], scale);
            })?
        };
        Ok(())
    }
}
