//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Host-facing results observe deferred physical datums and carry enums as their current labels, through SQL's type-output owners.

use super::SQLResult;
use crate::expr::enums::{
    needs_catalog_output, render_catalog_values, EnumLabelCatalog, ExtensionOutput,
};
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
    render_result(catalog, result, ExtensionOutput::Text)
}

/// Observe deferred fields and enum labels, keeping validated extension
/// values in their typed form for callers that support the envelope.
pub fn render_binding_values(
    catalog: &dyn EnumLabelCatalog,
    result: &mut SQLResult,
) -> Result<(), SQLError> {
    render_result(Some(catalog), result, ExtensionOutput::Typed)
}

fn render_result(
    catalog: Option<&dyn EnumLabelCatalog>,
    result: &mut SQLResult,
    extensions: ExtensionOutput,
) -> Result<(), SQLError> {
    for row in &mut result.rows {
        for value in row.values_mut() {
            render_output(catalog, value, extensions)?;
        }
    }
    for row in result.positional_rows.iter_mut().flatten() {
        for value in row {
            render_output(catalog, value, extensions)?;
        }
    }
    Ok(())
}

pub(crate) fn render_value(
    catalog: Option<&dyn EnumLabelCatalog>,
    value: &mut Value,
) -> Result<(), SQLError> {
    render_output(catalog, value, ExtensionOutput::Text)
}

fn render_output(
    catalog: Option<&dyn EnumLabelCatalog>,
    value: &mut Value,
    extensions: ExtensionOutput,
) -> Result<(), SQLError> {
    let carriers = output_carriers(value);
    if carriers.datum {
        *value = read_datums(value, catalog)?;
    }
    // Datum decoding can reveal an enum. Preserve the original complete datum
    // phase before any enum-label lookup, including its first-error boundary.
    if carriers.enumeration || carriers.extension || (carriers.datum && needs_catalog_output(value))
    {
        *value = render_catalog_values(
            catalog,
            value,
            &uqa_core::memory::ProductionControl::uncontrolled(),
            extensions,
        )?
        .into_uncontrolled()
        .expect("ordinary catalog output");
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
