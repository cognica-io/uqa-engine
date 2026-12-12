//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Checked views over a `PostgreSQL` MCV datum. Each item refers to at most one dictionary entry per dimension.

use super::{invalid, layout::Items, Storage};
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
    items: Items<'a>,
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
        let mut columns = ProductionVec::new(control);
        let items = Items::read(bytes, |dictionary| {
            let ty = type_by_oid_with_control(dictionary.oid, catalog, &control)?;
            if dictionary.storage != Storage::new(&ty)? {
                return Err(invalid());
            }
            let mut values = ProductionVec::new(control);
            dictionary.visit(|field| {
                values.push_copy(field)?;
                Ok(())
            })?;
            let values = values.finish()?;
            columns.push_produced(
                control.finish(Dictionary { ty, values }, control.empty_reservation())?,
            )?;
            Ok(())
        })?;
        Ok(Self {
            columns: columns.finish()?,
            items,
        })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The SQL set-returning function and `pg_stats_ext` use the same item
    /// order, type output procedures, and null bitmap.
    pub fn projected_item(
        &self,
        index: usize,
        catalog: Option<&dyn SQLValueCatalog>,
        control: ProductionControl<'_>,
    ) -> Result<Produced<[Value; 4]>, SQLError> {
        let item = self.item(index, catalog, control)?;
        let mut texts = ProductionVec::new(control);
        let mut nulls = ProductionVec::new(control);
        for (value, column) in item.values.iter().zip(self.columns.iter()) {
            let null = matches!(value, Value::Null);
            nulls.push_produced(control.finish(Value::Bool(null), control.empty_reservation())?)?;
            let text = if null {
                control.finish(Value::Null, control.empty_reservation())?
            } else {
                let (text, memory) = crate::result::format_postgres_text_with_catalog_and_control(
                    value, &column.ty, catalog, &control,
                )?
                .into_parts();
                control.finish(Value::Str(text), memory)?
            };
            texts.push_produced(text)?;
        }
        let make = |values: ProductionVec<'_, Value>| -> Result<_, SQLError> {
            Ok(
                uqa_core::ArrayValue::try_new_with_control(values.finish()?, &control)?
                    .ok_or_else(invalid)?
                    .into_parts(),
            )
        };
        let (texts, text_memory) = make(texts)?;
        let (nulls, null_memory) = make(nulls)?;
        Ok(control.finish(
            [
                Value::Array(texts),
                Value::Array(nulls),
                Value::Float(item.frequency),
                Value::Float(item.base_frequency),
            ],
            control.combine(text_memory, null_memory),
        )?)
    }

    pub fn item(
        &self,
        index: usize,
        catalog: Option<&dyn SQLValueCatalog>,
        control: ProductionControl<'_>,
    ) -> Result<CommonItem, SQLError> {
        control.check()?;
        let entry = self.items.get(index)?;
        let mut values = ProductionVec::new(control);
        for (position, column) in entry.positions.into_iter().zip(self.columns.iter()) {
            let value = if let Some(position) = position {
                inline::read_field(column.values[position], &column.ty, catalog, &control)?
            } else {
                control.finish(Value::Null, control.empty_reservation())?
            };
            values.push_produced(value)?;
        }
        Ok(CommonItem {
            values: values.finish()?,
            frequency: entry.frequency,
            base_frequency: entry.base_frequency,
        })
    }
}
