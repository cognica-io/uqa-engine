//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Apply catalog casts to a value whose source and destination types are already known.

use super::{ColumnType, EngineHook, Produced, ProductionControl, Result, SQLError, Value};
use crate::{
    ast::CastContext,
    catalog::casts::{CastConversion, CastKey},
    type_resolution::{declared_cast, CastArguments},
};
use uqa_core::memory::ProductionVec;

/// Keep the SQL assignment and expression paths on the same procedure and I/O rules.
pub(crate) fn convert(
    engine: &dyn EngineHook,
    value: &Value,
    source: &ColumnType,
    target: &ColumnType,
    context: CastContext,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Value>>> {
    let Some(catalog) = engine.enum_labels() else {
        return Ok(None);
    };
    let Some(row) = declared_cast(source, target, Some(catalog), context) else {
        return Ok(None);
    };
    control.check()?;
    let result = match row.conversion {
        CastConversion::Function { arguments, .. } => {
            let key = CastKey::for_types(source, target)
                .ok_or_else(|| SQLError::Internal("missing cast types".into()))?;
            let binding = catalog
                .value_cast_binding(key.source.get(), key.target.get(), control)?
                .ok_or_else(|| SQLError::Internal("missing cast procedure".into()))?;
            let mut inputs = ProductionVec::new(*control);
            let (first, memory) = control.copy_value(value)?.into_parts();
            inputs.push_produced(control.finish((None, first), memory)?)?;
            for extra in CastArguments::new(usize::from(arguments), target, context).values() {
                inputs
                    .push_produced(control.finish((None, extra), control.empty_reservation())?)?;
            }
            let inputs = inputs.finish()?;
            if binding.builtin {
                crate::expr::eval_builtin_function_call_with_control(
                    &binding.name,
                    Some(&binding),
                    inputs,
                    control,
                    &crate::expr::EvalContext::new(None, &[]).with_engine(engine),
                )?
            } else {
                engine
                    .call_bound_user_function_with_control(&binding, &inputs, control)
                    .ok_or_else(|| SQLError::Internal("missing bound cast invocation".into()))??
            }
        }
        CastConversion::InputOutput if !matches!(value, Value::Null) => {
            let output = crate::result::format_postgres_text_with_catalog_and_control(
                value,
                source,
                Some(catalog),
                control,
            )?;
            if super::requires_catalog_constant_input(target) {
                super::read_catalog_input_with_control(&output, target, engine, control)?
            } else {
                let (text, memory) = output.into_parts();
                let input = control.finish(Value::Str(text), memory)?;
                super::cast_value_with_type_resolution_with_control(
                    &input,
                    None,
                    &target.catalog_name_with_control(control)?,
                    Some(engine),
                    control,
                )?
            }
        }
        CastConversion::Binary => return binary(value, source, target, catalog, control).map(Some),
        CastConversion::InputOutput => control.copy_value(value)?,
    };
    Ok(Some(result))
}

fn binary(
    value: &Value,
    source: &ColumnType,
    target: &ColumnType,
    catalog: &dyn crate::expr::SQLValueCatalog,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use crate::expr::{datums, ValueCompositeCatalog};
    if matches!(value, Value::Null) {
        return Ok(control.copy_value(value)?);
    }
    let decoded;
    let physical;
    // Cast the SQL datum itself. A table's extension frame also carries a local object
    // identity and format, which belong to the source type and cannot be relabelled.
    let payload = if let ColumnType::Base(reference) = source {
        let value = if let Value::Datum(datum) = value {
            decoded = datums::read_with_value_catalog_and_control(datum, Some(catalog), control)?;
            &*decoded
        } else {
            value
        };
        let Value::Extension(extension) = value else {
            return Err(datums::encoding::invalid());
        };
        if extension.identity().ty.object() != reference.object_id {
            return Err(datums::encoding::invalid());
        }
        extension.payload()
    } else {
        physical = datums::encoding::encode(
            value,
            source,
            Some(&ValueCompositeCatalog(Some(catalog))),
            control,
        )?;
        &*physical
    };
    if let ColumnType::Base(reference) = target {
        return catalog.admit_base_payload(reference, payload, control);
    }
    datums::inline::read_field(payload, target, Some(catalog), control)
}
