//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A build retains each key once. After spilling the tuples in heap order,
//! exchanging two positions changes only their encrypted ordinal records.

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
    Spilled(Box<Disk>),
}

pub(super) struct Disk {
    rows: IndexedSpill,
    slots: BlockTemporaryFile<ORDINAL_BYTES>,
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
            Self::Spilled(disk) => return disk.push(position, values),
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
        let mut disk = Box::new(Disk {
            rows: IndexedSpill::new(schema).map_err(physical_exec_error)?,
            slots: BlockTemporaryFile::new().map_err(io)?,
        });
        for (index, key) in keys.iter_mut() {
            control.cancellation().check()?;
            disk.push(*index, std::mem::take(key))?;
        }
        disk.push(position, values)?;
        *self = Self::Spilled(disk);
        Ok(())
    }

    pub(super) fn ordinal(&mut self, index: u64) -> Result<usize, SQLError> {
        let ordinal = match self {
            Self::Resident { keys, .. } => keys[usize::try_from(index).expect("resident slot")].0,
            Self::Spilled(disk) => disk.slot(index)?,
        };
        usize::try_from(ordinal).map_err(|_| MemoryError::SizeOverflow.into())
    }

    pub(super) fn swap(&mut self, a: u64, b: u64) -> Result<(), SQLError> {
        if a == b {
            return Ok(());
        }
        match self {
            Self::Resident { keys, .. } => keys.swap(
                usize::try_from(a).expect("resident slot"),
                usize::try_from(b).expect("resident slot"),
            ),
            Self::Spilled(disk) => {
                let left = disk.slot(a)?;
                let right = disk.slot(b)?;
                disk.write(a, right)?;
                disk.write(b, left)?;
            }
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
            Self::Resident { keys, .. } => {
                let (i, left) = &keys[usize::try_from(a).expect("resident slot")];
                let (j, right) = &keys[usize::try_from(b).expect("resident slot")];
                compare((*i, left), (*j, right))
            }
            Self::Spilled(disk) => {
                let i = disk.slot(a)?;
                let j = disk.slot(b)?;
                let left = disk
                    .rows
                    .get(i)
                    .map_err(physical_exec_error)?
                    .into_physical_values();
                let right = disk
                    .rows
                    .get(j)
                    .map_err(physical_exec_error)?
                    .into_physical_values();
                compare((i, &left), (j, &right))
            }
        })
    }
}

impl Disk {
    fn push(&mut self, index: u64, values: Vec<Value>) -> Result<(), SQLError> {
        self.rows
            .push(&PhysicalRow::from_values(values))
            .map_err(physical_exec_error)?;
        self.slots.write_all(&index.to_le_bytes()).map_err(io)
    }

    fn seek(&mut self, index: u64) -> Result<(), SQLError> {
        let offset = index
            .checked_mul(ORDINAL_BYTES as u64)
            .ok_or(MemoryError::SizeOverflow)?;
        self.slots.seek(SeekFrom::Start(offset)).map_err(io)?;
        Ok(())
    }

    fn slot(&mut self, index: u64) -> Result<u64, SQLError> {
        self.seek(index)?;
        let mut bytes = [0; ORDINAL_BYTES];
        self.slots.read_exact(&mut bytes).map_err(io)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn write(&mut self, index: u64, value: u64) -> Result<(), SQLError> {
        self.seek(index)?;
        self.slots.write_all(&value.to_le_bytes()).map_err(io)
    }
}
