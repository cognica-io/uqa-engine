//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18's MCV list stores sorted per-column dictionaries, then null flags, frequencies and dictionary positions for each group.

use super::{dimensions, header, invalid, Input, StatisticsKind};
use crate::{
    catalog::type_metadata::{pg_type_by_value, pg_type_len, pg_type_oid},
    expr::{datums::encoding, SQLValueCatalog, ValueCompositeCatalog},
    postgres_sort::sort_by,
    schema::statistics::{MAX_DIMENSIONS, MAX_TARGET},
    ColumnType, SQLError,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

mod input;
mod layout;
pub use input::{CommonItem, CommonList};
pub(super) use layout::validate;

/// The sample row owns the representative values. Ranks preserve the comparison and collation decisions made during grouping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CommonGroup {
    pub row: usize,
    pub ranks: [usize; MAX_DIMENSIONS],
    pub frequency: f64,
    pub base_frequency: f64,
}

#[derive(Clone, Copy, Default)]
struct Positions {
    nulls: [u8; MAX_DIMENSIONS],
    positions: [u16; MAX_DIMENSIONS],
}

// DimensionInfo consists of four int32 fields, a bool and padding to int32 alignment.
const INFO_BYTES: usize = 5 * size_of::<i32>();

#[derive(Clone, Copy, PartialEq, Eq)]
struct Storage {
    length: i32,
    by_value: bool,
}

impl Storage {
    fn new(ty: &ColumnType) -> Result<Self, SQLError> {
        let length = i32::try_from(pg_type_len(ty)).map_err(|_| invalid())?;
        Self::from_parts(length, pg_type_by_value(ty))
    }

    fn from_parts(length: i32, by_value: bool) -> Result<Self, SQLError> {
        if (length != -1 && length <= 0) || (by_value && !matches!(length, 1 | 2 | 4 | 8)) {
            return Err(invalid());
        }
        Ok(Self { length, by_value })
    }

    fn space(self, physical: usize) -> Result<usize, SQLError> {
        if self.by_value {
            return Ok(0);
        }
        crate::expr::datums::inline::align(physical, b'd')
    }
}

fn item_count(count: usize) -> Result<(), SQLError> {
    if (1..=MAX_TARGET as usize).contains(&count) {
        Ok(())
    } else {
        Err(invalid())
    }
}

pub fn encode<'s>(
    columns: impl ExactSizeIterator<Item = (&'s ColumnType, &'s [Value])> + Clone,
    groups: &[CommonGroup],
    catalog: Option<&dyn SQLValueCatalog>,
    control: ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    item_count(groups.len())?;
    let count = columns.len();
    let mut bytes = header(StatisticsKind::MCV, groups.len(), control)?;
    bytes.extend_from_slice(&dimensions(count)?.to_le_bytes())?;
    for (ty, _) in columns.clone() {
        let oid = u32::try_from(pg_type_oid(ty)).map_err(|_| invalid())?;
        bytes.extend_from_slice(&oid.to_le_bytes())?;
    }
    let descriptors = bytes.len();
    encoding::pad_to(&mut bytes, descriptors + count * INFO_BYTES)?;
    let mut entries = ProductionVec::new(control);
    entries.reserve(groups.len())?;
    for _ in groups {
        entries.push_copy(Positions::default())?;
    }
    let mut dictionary = DictionaryBuilder {
        groups,
        entries: entries.as_mut_slice(),
        control,
        catalog: ValueCompositeCatalog(catalog),
    };
    for (index, (ty, values)) in columns.enumerate() {
        let fields = dictionary.append(index, ty, values, &mut bytes)?;
        let begin = descriptors + index * INFO_BYTES;
        for (slot, field) in bytes.as_mut_slice()[begin..begin + INFO_BYTES]
            .chunks_exact_mut(size_of::<i32>())
            .zip(fields)
        {
            slot.copy_from_slice(&field.to_le_bytes());
        }
    }
    for (group, entry) in groups.iter().zip(entries.iter()) {
        bytes.extend_from_slice(&entry.nulls[..count])?;
        bytes.extend_from_slice(&group.frequency.to_le_bytes())?;
        bytes.extend_from_slice(&group.base_frequency.to_le_bytes())?;
        for index in &entry.positions[..count] {
            bytes.extend_from_slice(&index.to_le_bytes())?;
        }
    }
    Ok(bytes.finish()?)
}

struct DictionaryBuilder<'a, 'c> {
    groups: &'a [CommonGroup],
    entries: &'a mut [Positions],
    control: ProductionControl<'c>,
    catalog: ValueCompositeCatalog<'a>,
}

impl DictionaryBuilder<'_, '_> {
    fn append(
        &mut self,
        index: usize,
        ty: &ColumnType,
        values: &[Value],
        bytes: &mut ProductionVec<'_, u8>,
    ) -> Result<[i32; 5], SQLError> {
        let storage = Storage::new(ty)?;
        let mut order = ProductionVec::new(self.control);
        for (i, group) in self.groups.iter().enumerate() {
            if matches!(values.get(group.row).ok_or_else(invalid)?, Value::Null) {
                self.entries[i].nulls[index] = 1;
            } else {
                order.push_copy(i)?;
            }
        }
        let rank = |i: usize| self.groups[i].ranks[index];
        sort_by(order.as_mut_slice(), &self.control, &|&left, &right| {
            Ok(rank(left).cmp(&rank(right)))
        })?;
        let mut last = None;
        let mut count = 0_u16;
        let mut aligned = 0_usize;
        let start = bytes.len();
        for &item in order.iter() {
            self.control.check()?;
            if last != Some(rank(item)) {
                let value = &values[self.groups[item].row];
                let encoded = encoding::encode(value, ty, Some(&self.catalog), &self.control)?;
                let before = bytes.len();
                if storage.length == -1 {
                    let length = u32::try_from(encoded.len()).map_err(|_| invalid())?;
                    bytes.extend_from_slice(&length.to_le_bytes())?;
                } else if encoded.len() != storage.length as usize {
                    return Err(invalid());
                }
                bytes.extend_from_slice(&encoded)?;
                aligned = aligned
                    .checked_add(storage.space(bytes.len() - before)?)
                    .ok_or_else(invalid)?;
                count = count.checked_add(1).ok_or_else(invalid)?;
                last = Some(rank(item));
            }
            self.entries[item].positions[index] = count - 1;
        }
        Ok([
            i32::from(count),
            i32::try_from(bytes.len() - start).map_err(|_| invalid())?,
            i32::try_from(aligned).map_err(|_| invalid())?,
            storage.length,
            i32::from(storage.by_value),
        ])
    }
}
