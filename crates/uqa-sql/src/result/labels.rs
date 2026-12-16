//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Host-facing results observe deferred physical datums and carry enums as their current labels, through SQL's type-output owners.

use super::SQLResult;
use crate::expr::enums::{contains_enum_carrier, render_enum_labels, EnumLabelCatalog};
use crate::expr::observations::output_carriers;
use crate::SQLError;
use uqa_core::Value;

#[cfg(test)]
mod tests;

/// Read deferred datums and replace enum carriers in named and positional results by their current labels. This output boundary preserves declared column types and recursive carrier metadata.
pub fn render_result_enum_labels(
    catalog: Option<&dyn EnumLabelCatalog>,
    result: &mut SQLResult,
) -> Result<(), SQLError> {
    // PostgreSQL chooses the output procedure when it delivers the first
    // tuple, even when a particular output column is null.
    if !result.rows.is_empty()
        || result
            .positional_rows
            .as_ref()
            .is_some_and(|rows| !rows.is_empty())
    {
        for ty in result.column_types.iter().flatten() {
            if let crate::ColumnType::Shell(_) = ty {
                return Err(SQLError::Routine {
                    sqlstate: "42704".into(),
                    message: format!("type {} is only a shell", ty.display_name()),
                });
            }
        }
    }
    for row in &mut result.rows {
        for value in row.values_mut() {
            render_value(catalog, value)?;
        }
    }
    for row in result.positional_rows.iter_mut().flatten() {
        for value in row {
            render_value(catalog, value)?;
        }
    }
    Ok(())
}

fn render_value(catalog: Option<&dyn EnumLabelCatalog>, value: &mut Value) -> Result<(), SQLError> {
    let carriers = output_carriers(value);
    if carriers.extension {
        return Err(crate::expr::missing_type_output());
    }
    if carriers.datum {
        *value = read_datums(value, catalog)?;
    }
    // Datum decoding can reveal an enum. Preserve the original complete datum
    // phase before any enum-label lookup, including its first-error boundary.
    if carriers.enumeration || (carriers.datum && contains_enum_carrier(value)) {
        *value = render_enum_labels(catalog, value)?;
    }
    Ok(())
}

fn read_datums(value: &Value, catalog: Option<&dyn EnumLabelCatalog>) -> Result<Value, SQLError> {
    Ok(match value {
        Value::Datum(datum) => read_datums(
            &*crate::expr::datums::read_with_value_catalog_and_control(
                datum,
                catalog,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?,
            catalog,
        )?,
        Value::Array(array) => Value::Array(
            uqa_core::ArrayValue::with_lower_bounds(
                array
                    .elements()
                    .iter()
                    .map(|value| read_datums(value, catalog))
                    .collect::<Result<_, _>>()?,
                array.lower_bounds().to_vec(),
            )
            .ok_or_else(|| SQLError::Internal("datum output changed array shape".into()))?
            .with_element_type_oid(array.element_type_oid()),
        ),
        Value::List(values) => Value::List(
            values
                .iter()
                .map(|value| read_datums(value, catalog))
                .collect::<Result<_, _>>()?,
        ),
        Value::Row(values) => Value::Row(
            values.clone().with_values(
                values
                    .iter()
                    .map(|value| read_datums(value, catalog))
                    .collect::<Result<_, _>>()?,
            )?,
        ),
        Value::Record(fields) => Value::Record(uqa_core::RecordValue::from_shared_parts(
            fields
                .values()
                .iter()
                .map(|value| read_datums(value, catalog))
                .collect::<Result<_, SQLError>>()?,
            fields.descriptor().clone(),
        )?),
        Value::Map(values) => Value::Map(
            values
                .iter()
                .map(|(name, value)| Ok((name.clone(), read_datums(value, catalog)?)))
                .collect::<Result<_, SQLError>>()?,
        ),
        other => other.clone(),
    })
}
