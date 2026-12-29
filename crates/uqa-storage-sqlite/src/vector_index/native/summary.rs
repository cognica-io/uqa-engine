//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read the fixed field summary and publish it with the ordinal replacement.

use super::{blob, Family, NativeRecordOwner, NativeSnapshot, NativeVectorRead, Result};
use crate::mvcc::native::{vector_sum_parts, NativeRecord};
use rusqlite::types::ValueRef;
use uqa_storage::{
    read_control::StorageReadControl,
    vector_index::{SharedUnitSum, UnitVectorSum},
    KeyValueBatch,
};

impl NativeSnapshot {
    pub(in crate::vector_index) fn vector_sum(
        &self,
        owner: Option<NativeRecordOwner>,
        field: &[u8],
        dimensions: u32,
        control: &StorageReadControl,
    ) -> Result<SharedUnitSum> {
        control.check()?;
        let Some(owner) = owner else {
            return Ok(SharedUnitSum::default());
        };
        let mut sum = SharedUnitSum::default();
        for range in vector_sum_parts(dimensions as usize) {
            let offset = i64::try_from(range.start).map_err(|_| {
                uqa_storage::mvcc::VersionError::InvalidEncoding("oversized vector summary offset")
            })?;
            let part = self.read_row_controlled(
                Family::VectorSums,
                owner,
                &[ValueRef::Text(field), ValueRef::Integer(offset)],
                control,
                |row| Ok(SharedUnitSum::decode(blob(row[3])?, control)?),
            )?;
            let Some(part) = part else {
                if offset == 0 {
                    return Ok(sum);
                }
                return Err(uqa_storage::mvcc::VersionError::InvalidEncoding(
                    "missing vector summary part",
                )
                .into());
            };
            sum.append_part(&part, dimensions, range, control)?;
        }
        Ok(sum)
    }
}

impl NativeVectorRead<'_> {
    pub(in crate::vector_index) fn stage_sum(
        &self,
        batch: &mut dyn KeyValueBatch,
        owner: NativeRecordOwner,
        document: i64,
        insert: impl FnOnce(&mut UnitVectorSum) -> Result<()>,
    ) -> Result<()> {
        let control = &self.snapshot.control;
        let mut sum = self.snapshot.vector_sum(
            Some(owner),
            self.index.field.as_bytes(),
            self.index.dimensions,
            control,
        )?;
        let value = sum.edit(self.index.dimensions, control.memory())?;
        self.visit_ordinals(
            &[self.field(), ValueRef::Integer(document)],
            |_, _, vector| {
                value.remove_stored(vector)?;
                Ok(())
            },
        )?;
        insert(value)?;
        for range in vector_sum_parts(self.index.dimensions as usize) {
            let offset = i64::try_from(range.start).map_err(|_| {
                uqa_storage::mvcc::VersionError::InvalidEncoding("oversized vector summary offset")
            })?;
            let encoded = sum.encode_range(range, control)?;
            let record = NativeRecord::encode(
                Family::VectorSums,
                owner,
                &[
                    ValueRef::Text(self.index.table.as_bytes()),
                    self.field(),
                    ValueRef::Integer(offset),
                    ValueRef::Blob(&encoded),
                ],
                control,
            )?;
            batch.replace_vector_sum(record.key(), record.row())?;
        }
        Ok(())
    }
}
