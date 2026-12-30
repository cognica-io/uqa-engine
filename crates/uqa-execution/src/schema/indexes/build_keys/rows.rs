//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep the evaluated keys in input order when they spill. The sort mutates
//! only a permutation, retained in the space left by the two read windows.

use super::{SQLError, StorageReadControl, Value};
use crate::{physical::physical_exec_error, IndexedSpill, PhysicalRow, RowSchema};
use std::io::{Read, Seek, SeekFrom, Write};
use uqa_core::memory::{BudgetedVec, MemoryBudget, MemoryError, MemoryReservation};
use uqa_storage::temporary_file::BlockTemporaryFile;

const ORDINAL_BYTES: usize = size_of::<u64>();

pub(super) enum Keys {
    Resident {
        keys: BudgetedVec<(u64, Vec<Value>)>,
        payload: MemoryReservation,
    },
    Spilled(Box<IndexedSpill>),
}

pub(super) enum SortRows<'a> {
    Resident(&'a mut [(u64, Vec<Value>)]),
    Spilled {
        rows: crate::spill::IndexedPairs<'a>,
        slots: Positions,
    },
}

pub(super) enum Positions {
    Resident(BudgetedVec<u32>),
    File(BlockTemporaryFile<ORDINAL_BYTES>),
}

fn append(disk: &mut IndexedSpill, values: Vec<Value>) -> Result<(), SQLError> {
    disk.push(&PhysicalRow::from_values(values))
        .map_err(physical_exec_error)
}

fn io(error: std::io::Error) -> SQLError {
    physical_exec_error(crate::ExecError::Other(format!(
        "index build position file: {error}"
    )))
}

impl Keys {
    pub(super) fn new(memory: &MemoryBudget) -> Self {
        Self::Resident {
            keys: BudgetedVec::new(memory),
            payload: memory.empty_reservation(),
        }
    }

    fn reserve(
        keys: &mut BudgetedVec<(u64, Vec<Value>)>,
        values: &Vec<Value>,
        control: &StorageReadControl,
    ) -> Result<MemoryReservation, SQLError> {
        keys.reserve(1)?;
        let mut memory = keys.budget().reserve(
            values
                .capacity()
                .checked_mul(size_of::<Value>())
                .ok_or(MemoryError::SizeOverflow)?,
        )?;
        for value in values {
            memory.absorb(value.reserve_retained_payload(keys.budget(), control.cancellation())?);
        }
        Ok(memory)
    }

    pub(super) fn push(
        &mut self,
        position: i64,
        values: Vec<Value>,
        control: &StorageReadControl,
    ) -> Result<(), SQLError> {
        let position = position.cast_unsigned();
        let (keys, payload) = match self {
            Self::Resident { keys, payload } => (keys, payload),
            Self::Spilled(disk) => return append(disk, values),
        };
        match Self::reserve(keys, &values, control) {
            Ok(held) => {
                keys.push((position, values))?;
                payload.absorb(held);
                return Ok(());
            }
            Err(SQLError::Memory(MemoryError::Limit { .. })) => (),
            Err(error) => return Err(error),
        }
        let schema = RowSchema::with_internal_relation_types(
            uqa_sql::ast::InternalRelationId::allocate(),
            vec![None; values.len()],
        );
        let mut disk = Box::new(IndexedSpill::new(schema).map_err(physical_exec_error)?);
        for (_, key) in keys.iter_mut() {
            control.cancellation().check()?;
            append(&mut disk, std::mem::take(key))?;
        }
        append(&mut disk, values)?;
        *self = Self::Spilled(disk);
        Ok(())
    }

    pub(super) fn sort_rows(
        &mut self,
        control: &StorageReadControl,
        allow_cache: bool,
    ) -> Result<SortRows<'_>, SQLError> {
        match self {
            Self::Resident { keys, .. } => Ok(SortRows::Resident(keys)),
            Self::Spilled(spill) => {
                let len = spill.len();
                let (rows, slots) = if allow_cache {
                    (
                        crate::spill::IndexedPairs::new(spill, control.memory())?,
                        Positions::new(len, control)?,
                    )
                } else {
                    (
                        crate::spill::IndexedPairs::unbuffered(spill),
                        Positions::file(0..len, control)?,
                    )
                };
                Ok(SortRows::Spilled { rows, slots })
            }
        }
    }
}

impl SortRows<'_> {
    /// Demote the current permutation, including all preceding partition
    /// exchanges. Required comparison workspace takes priority over I/O savings.
    pub(super) fn release_cache(&mut self, control: &StorageReadControl) -> Result<bool, SQLError> {
        let Self::Spilled { rows, slots } = self else {
            return Ok(false);
        };
        let released = rows.release_windows();
        if let Positions::Resident(positions) = slots {
            *slots = Positions::file(positions.iter().copied().map(u64::from), control)?;
            return Ok(true);
        }
        Ok(released)
    }

    pub(super) fn ordinal(&mut self, index: u64) -> Result<usize, SQLError> {
        let ordinal = match self {
            Self::Resident(keys) => keys[usize::try_from(index).expect("resident slot")].0,
            Self::Spilled { slots, .. } => slots.slot(index)?,
        };
        usize::try_from(ordinal).map_err(|_| MemoryError::SizeOverflow.into())
    }

    pub(super) fn swap(&mut self, a: u64, b: u64) -> Result<(), SQLError> {
        if a == b {
            return Ok(());
        }
        match self {
            Self::Resident(keys) => keys.swap(
                usize::try_from(a).expect("resident slot"),
                usize::try_from(b).expect("resident slot"),
            ),
            Self::Spilled { slots, .. } => slots.swap(a, b)?,
        }
        Ok(())
    }

    pub(super) fn with_pair<T>(
        &mut self,
        a: u64,
        b: u64,
        compare: impl FnOnce((u64, &[Value]), (u64, &[Value])) -> T,
    ) -> Result<T, SQLError> {
        Ok(match self {
            Self::Resident(keys) => {
                let (i, left) = &keys[usize::try_from(a).expect("resident slot")];
                let (j, right) = &keys[usize::try_from(b).expect("resident slot")];
                compare((*i, left), (*j, right))
            }
            Self::Spilled { rows, slots } => {
                let i = slots.slot(a)?;
                let j = slots.slot(b)?;
                let (left, right) = rows.get(i, j).map_err(physical_exec_error)?;
                let left = left.into_physical_values();
                let right = right.into_physical_values();
                compare((i, &left), (j, &right))
            }
        })
    }
}

impl Positions {
    fn new(len: u64, control: &StorageReadControl) -> Result<Self, SQLError> {
        if let Ok(len) = u32::try_from(len) {
            let mut positions = BudgetedVec::new(control.memory());
            match positions.reserve(len as usize) {
                Ok(()) => {
                    for i in 0..len {
                        control.cancellation().check()?;
                        positions.push(i)?;
                    }
                    return Ok(Self::Resident(positions));
                }
                Err(MemoryError::Limit { .. }) => (),
                Err(e) => return Err(e.into()),
            }
        }
        Self::file(0..len, control)
    }

    fn file(
        positions: impl Iterator<Item = u64>,
        control: &StorageReadControl,
    ) -> Result<Self, SQLError> {
        let mut file = BlockTemporaryFile::new().map_err(io)?;
        for index in positions {
            control.cancellation().check()?;
            file.write_all(&index.to_le_bytes()).map_err(io)?;
        }
        Ok(Self::File(file))
    }

    fn slot(&mut self, index: u64) -> Result<u64, SQLError> {
        match self {
            Self::Resident(positions) => Ok(u64::from(
                positions[usize::try_from(index).expect("resident slot")],
            )),
            Self::File(file) => read_slot(file, index),
        }
    }

    fn swap(&mut self, a: u64, b: u64) -> Result<(), SQLError> {
        match self {
            Self::Resident(positions) => positions.swap(
                usize::try_from(a).expect("resident slot"),
                usize::try_from(b).expect("resident slot"),
            ),
            Self::File(file) => {
                let left = read_slot(file, a)?;
                let right = read_slot(file, b)?;
                seek(file, a)?;
                file.write_all(&right.to_le_bytes()).map_err(io)?;
                seek(file, b)?;
                file.write_all(&left.to_le_bytes()).map_err(io)?;
            }
        }
        Ok(())
    }
}

fn seek(file: &mut BlockTemporaryFile<ORDINAL_BYTES>, index: u64) -> Result<(), SQLError> {
    let offset = index
        .checked_mul(ORDINAL_BYTES as u64)
        .ok_or(MemoryError::SizeOverflow)?;
    file.seek(SeekFrom::Start(offset)).map_err(io)?;
    Ok(())
}

fn read_slot(file: &mut BlockTemporaryFile<ORDINAL_BYTES>, index: u64) -> Result<u64, SQLError> {
    seek(file, index)?;
    let mut bytes = [0; ORDINAL_BYTES];
    file.read_exact(&mut bytes).map_err(io)?;
    Ok(u64::from_le_bytes(bytes))
}
