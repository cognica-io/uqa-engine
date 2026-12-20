//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stateful sequence dispatch and built-in function-family routing.

use super::{to_i64, value_to_string_with_control, EvalContext, Result, SQLError, Value};
use crate::catalog::builtin_routines::SequenceFunction;

use uqa_core::memory::{Produced, ProductionControl};

type ScalarDispatcher =
    fn(&str, &[Value], &ProductionControl<'_>) -> Option<Result<Produced<Value>>>;

const FAMILIES: &[ScalarDispatcher] = &[
    super::scalar_core::eval_core_functions_with_control,
    super::scalar_math::eval_math_functions_with_control,
    super::scalar_temporal::eval_temporal_functions_with_control,
    super::scalar_json::eval_json_functions_with_control,
    super::scalar_array::eval_array_functions_with_control,
    super::scalar_postgres::eval_postgres_functions_with_control,
    super::scalar_range::eval_range_functions_with_control,
    super::scalar_geospatial::eval_geospatial_functions_with_control,
];

// -------------------------------------------------------------------------
// Built-in scalar functions
// -------------------------------------------------------------------------

/// Dispatch table for built-in scalar SQL functions. Function
/// names are lower-cased before lookup.
pub(super) fn eval_sequence_function(
    operation: SequenceFunction,
    args: &[Value],
    ctx: &EvalContext<'_>,
) -> Result<Value> {
    eval_sequence_function_with_control(operation, args, ctx, &ProductionControl::uncontrolled())
        .map(|value| value.into_uncontrolled().expect("ordinary sequence result"))
}

pub(super) fn eval_sequence_function_with_control(
    operation: SequenceFunction,
    args: &[Value],
    ctx: &EvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let name = operation
        .signatures()
        .next()
        .expect("sequence procedure")
        .name;
    let engine = ctx.engine.ok_or_else(|| {
        SQLError::Unsupported(format!(
            "sequence function `{name}` requires an engine hook on the EvalContext"
        ))
    })?;
    if operation.signature(args.len()).is_none() {
        let expected = operation
            .signatures()
            .map(|entry| entry.argument_types.len().to_string())
            .collect::<Vec<_>>()
            .join(" or ");
        return Err(SQLError::BadArity {
            name: name.to_string(),
            expected,
            actual: args.len(),
        });
    }
    if args.iter().any(|argument| matches!(argument, Value::Null)) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    let value = match operation {
        SequenceFunction::Next => {
            with_sequence_name(&args[0], control, |name| engine.nextval(name))
        }
        SequenceFunction::Current => {
            with_sequence_name(&args[0], control, |name| engine.currval(name))
        }
        SequenceFunction::Last => engine.lastval(),
        SequenceFunction::Set => with_sequence_name(&args[0], control, |seq_name| {
            let n = to_i64(&args[1])?;
            let is_called = match args.get(2) {
                None => true,
                Some(Value::Bool(is_called)) => *is_called,
                Some(value) => {
                    return Err(SQLError::TypeMismatch(format!(
                        "setval requires a boolean third argument, got {value:?}"
                    )));
                }
            };
            engine.setval(seq_name, n, is_called)
        }),
    }?;
    Ok(control.finish(Value::Int(value), control.empty_reservation())?)
}

fn with_sequence_name<T>(
    value: &Value,
    control: &ProductionControl<'_>,
    read: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    control.check()?;
    if let Value::Str(name) = value {
        read(name)
    } else {
        let name = value_to_string_with_control(value, control)?;
        read(&name)
    }
}

/// `collation` is the call's input collation (`PostgreSQL`'s `inputcollid`), which collation-dependent built-ins consume.
#[cfg(test)]
pub(super) fn eval_scalar_function(name: &str, args: &[Value], collation: u32) -> Result<Value> {
    eval_scalar_function_with_context(name, args, &EvalContext::new(None, &[]), collation)
}

pub(super) fn eval_scalar_function_with_context(
    name: &str,
    args: &[Value],
    context: &EvalContext<'_>,
    collation: u32,
) -> Result<Value> {
    let control = ProductionControl::uncontrolled();
    evaluate_with_context(name, args, &control, context, collation, true)
        .map(|value| value.into_uncontrolled().expect("ordinary scalar result"))
}

fn session_temporal(
    name: &str,
    args: &[Value],
    context: &EvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    match name {
        "timezone" => Some(super::time::eval_timezone(args, Some(context), control)),
        "overlaps" => Some(super::time::overlaps(args, Some(context), control)),
        _ => None,
    }
}

fn eval_array_comparison_with_context(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
) -> Option<Result<Produced<Value>>> {
    if !matches!(
        name,
        "array_sort" | "array_remove" | "array_position" | "array_positions" | "array_replace"
    ) && crate::catalog::operators::CollectionOperator::from_label(name).is_none()
    {
        return None;
    }
    let catalog = context.engine.map(super::EngineValueCatalog);
    let catalog = catalog
        .as_ref()
        .map(|catalog| catalog as &dyn super::SQLValueCatalog);
    if matches!(name, "array_sort" | "array_remove" | "array_position") {
        super::scalar_array::eval_array_functions_with_catalog(name, args, control, catalog)
    } else {
        super::scalar_postgres::eval_postgres_arrays_with_catalog(name, args, control, catalog)
    }
}

#[cfg(test)]
pub(super) fn eval_generated_scalar_function_with_context(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    collation: u32,
) -> Result<Produced<Value>> {
    evaluate_with_context(name, args, control, context, collation, false)
}

pub(super) fn evaluate_with_context(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    context: &EvalContext<'_>,
    collation: u32,
    session_functions: bool,
) -> Result<Produced<Value>> {
    if let Some(value) =
        super::scalar_core::unbound_selection(name, args, control, context, collation)
    {
        return value;
    }
    let name = crate::semantics::native_routine_candidate(name);
    if session_functions {
        if let [array, count] = args {
            if name == crate::catalog::builtin_routines::ARRAY_SAMPLE.name {
                return super::scalar_postgres::sample(array, count, control);
            }
        }
    }
    if session_functions && name == "uuidv7" {
        return Ok(control.retain_external_value(super::uuid::eval_uuid_v7(args, Some(context))?)?);
    }
    if let Some(result) = session_temporal(name, args, context, control) {
        return result;
    }
    if let Some(result) = eval_array_comparison_with_context(name, args, control, context) {
        return result;
    }
    let catalog = context.engine.map(super::EngineValueCatalog);
    let collation = crate::catalog::collations::InputCollation::new(
        collation,
        catalog.as_ref().map(|c| c as &dyn super::SQLValueCatalog),
    );
    evaluate_families(
        name,
        args,
        collation,
        control,
        session_functions.then_some(context),
    )
}

#[cfg(test)]
pub(super) fn eval_generated_scalar_function(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    collation: u32,
) -> Result<Produced<Value>> {
    eval_generated_scalar_function_with_context(
        name,
        args,
        control,
        &EvalContext::new(None, &[]),
        collation,
    )
}

/// The generated-expression validator admits the native families. Ordinary SQL can additionally call volatile and catalog-dependent functions through its session.
fn evaluate_families(
    name: &str,
    args: &[Value],
    collation: crate::catalog::collations::InputCollation<'_>,
    control: &ProductionControl<'_>,
    session: Option<&EvalContext<'_>>,
) -> Result<Produced<Value>> {
    control.check()?;
    if super::builtin_scalar_function_strictness(name, args.len()) == Some(true)
        && args.iter().any(|argument| matches!(argument, Value::Null))
    {
        return control
            .finish(Value::Null, control.empty_reservation())
            .map_err(Into::into);
    }
    if let Some(result) =
        super::scalar_core::eval_collated_functions_with_control(name, args, collation, control)
    {
        return result;
    }
    for family in FAMILIES {
        if let Some(result) = family(name, args, control) {
            return result;
        }
    }
    if let Some(context) = session {
        let catalog = collation.catalog;
        let value = super::scalar_math::random_value(name)
            .or_else(|| super::scalar_temporal::eval_session_temporal(name, args))
            .or_else(|| super::scalar_json::eval_session_json(name, args, catalog))
            .or_else(|| super::call_dispatch::session_function(name, None, args, context))
            .or_else(|| super::scalar_postgres::eval_session_postgres(name, args));
        if let Some(value) = value {
            return Ok(control.retain_external_value(value?)?);
        }
    }
    Err(SQLError::UnknownFunction(name.to_string()))
}
