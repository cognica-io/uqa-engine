//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Checked views over a PostgreSQL MCV datum. Each item refers to at most one dictionary entry per dimension.

use super::{dimensions, invalid, item_count, Input, StatisticsKind, Storage, INFO_BYTES};
use crate::{
    expr::{datums::inline, type_by_oid_with_control, SQLValueCatalog},
    ColumnType, SQLError,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

struct Dictionary<'a> {
    ty: Produced<ColumnType>,
    values: Produced<Vec<&'a [u8]>>,
}

pub struct CommonList<'a> {
    columns: Produced<Vec<Dictionary<'a>>>,
    items: &'a [u8],
    stride: usize,
}

pub struct CommonItem {
    pub values: Produced<Vec<Value>>,
    pub frequency: f64,
    pub base_frequency: f64,
}

impl<'a> CommonList<'a> {
    pub fn read(
        bytes: &'a [u8],
        catalog: Option<&dyn SQLValueCatalog>,
        control: ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let mut input = Input(bytes);
        let count = input.count(StatisticsKind::MCV)?;
        item_count(count)?;
        let width = usize::from(u16::from_le_bytes(input.field()?));
        dimensions(width)?;
        let mut types = Input(input.take(width * size_of::<u32>())?);
        let mut descriptors = Input(input.take(width * INFO_BYTES)?);
        let mut columns = ProductionVec::new(control);
        for _ in 0..width {
            let oid = u32::from_le_bytes(types.field()?);
            let ty = type_by_oid_with_control(oid, catalog, &control)?;
            let storage = Storage::new(&ty)?;
            let distinct = u32::from_le_bytes(descriptors.field()?) as usize;
            let length = u32::from_le_bytes(descriptors.field()?) as usize;
            let aligned = u32::from_le_bytes(descriptors.field()?) as usize;
            if distinct > count
                || i32::from_le_bytes(descriptors.field()?) != storage.length
                || descriptors.field::<4>()?[0] != u8::from(storage.by_value)
            {
                return Err(invalid());
            }
            let values = storage.dictionary(input.take(length)?, distinct, aligned, control)?;
            columns.push_produced(
                control.finish(Dictionary { ty, values }, control.empty_reservation())?,
            )?;
        }
        let stride = 2 * size_of::<f64>() + width * (size_of::<u8>() + size_of::<u16>());
        if input.0.len() != stride * count {
            return Err(invalid());
        }
        Ok(Self {
            columns: columns.finish()?,
            items: input.0,
            stride,
        })
    }

    pub fn len(&self) -> usize {
        self.items.len() / self.stride
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn item(
        &self,
        index: usize,
        catalog: Option<&dyn SQLValueCatalog>,
        control: ProductionControl<'_>,
    ) -> Result<CommonItem, SQLError> {
        control.check()?;
        let mut input = Input(
            self.items
                .chunks_exact(self.stride)
                .nth(index)
                .ok_or_else(invalid)?,
        );
        let nulls = input.take(self.columns.len())?;
        let frequency = f64::from_le_bytes(input.field()?);
        let base_frequency = f64::from_le_bytes(input.field()?);
        if !(0.0..=1.0).contains(&frequency) || !(0.0..=1.0).contains(&base_frequency) {
            return Err(invalid());
        }
        let mut values = ProductionVec::new(control);
        for (&null, column) in nulls.iter().zip(self.columns.iter()) {
            let position = usize::from(u16::from_le_bytes(input.field()?));
            let value = match null {
                0 => {
                    let bytes = column.values.get(position).ok_or_else(invalid)?;
                    inline::read_field(bytes, &column.ty, catalog, &control)?
                }
                1 if position == 0 => control.finish(Value::Null, control.empty_reservation())?,
                _ => return Err(invalid()),
            };
            values.push_produced(value)?;
        }
        Ok(CommonItem {
            values: values.finish()?,
            frequency,
            base_frequency,
        })
    }
}

impl Storage {
    fn dictionary<'a>(
        self,
        bytes: &'a [u8],
        count: usize,
        aligned: usize,
        control: ProductionControl<'_>,
    ) -> Result<Produced<Vec<&'a [u8]>>, SQLError> {
        let mut input = Input(bytes);
        let mut space = 0_usize;
        let mut values = ProductionVec::new(control);
        for _ in 0..count {
            let before = input.0.len();
            let length = if self.length == -1 {
                u32::from_le_bytes(input.field()?) as usize
            } else {
                self.length as usize
            };
            values.push_copy(input.take(length)?)?;
            space = space
                .checked_add(self.space(before - input.0.len())?)
                .ok_or_else(invalid)?;
        }
        if space != aligned || !input.0.is_empty() {
            return Err(invalid());
        }
        Ok(values.finish()?)
    }
}
