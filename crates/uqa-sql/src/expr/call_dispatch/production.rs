//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluated arguments for validated generated built-ins keep their existing payload owner through SQL dispatch.

use super::{arguments::MovedArguments, named::builtin_named_args, EvaluatedArguments};
use crate::{
    ast::{FunctionBinding, FunctionDispatch},
    catalog::builtin_routines::datetime::DateTimeSignature,
    error::{Result, SQLError},
};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuiltinEvaluation {
    Session,
    Admitted,
}

/// Execute the selected built-in with session semantics and ordinary argument ownership.
pub fn eval_bound_builtin_function_call(
    binding: &FunctionBinding,
    arguments: EvaluatedArguments,
    context: &super::EvalContext<'_>,
) -> Result<Value> {
    let control = ProductionControl::uncontrolled();
    evaluate(
        &binding.name,
        Some(binding),
        control.finish(arguments, None)?,
        &control,
        context,
        BuiltinEvaluation::Session,
    )
    .map(|value| {
        value
            .into_uncontrolled()
            .expect("ordinary bound builtin result")
    })
}

/// Execute a built-in selected by generated-column validation. This boundary has no session, host-function or query callbacks; general runtime dispatch remains with `eval_function_call`. Argument values arrive already admitted by their producers.
pub fn eval_generated_function_call_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: Produced<EvaluatedArguments>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    eval_builtin_function_call_with_control(
        name,
        binding,
        arguments,
        control,
        &super::EvalContext::new(None, &[]),
    )
}

/// Execute SQL-owned native built-ins with admitted arguments and the caller's catalog/comparison context. Session and user-function callbacks keep their separate execution boundaries.
pub fn eval_builtin_function_call_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: Produced<EvaluatedArguments>,
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
) -> Result<Produced<Value>> {
    evaluate(
        name,
        binding,
        arguments,
        control,
        context,
        BuiltinEvaluation::Admitted,
    )
}

fn admit_call(
    binding: Option<&FunctionBinding>,
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
    evaluation: BuiltinEvaluation,
) -> Result<()> {
    if let Some(error) = binding.and_then(|binding| binding.resolution_error.as_ref()) {
        return Err(error.sql_error());
    }
    control.check()?;
    if evaluation == BuiltinEvaluation::Admitted && binding.is_some_and(|binding| !binding.builtin)
    {
        return Err(SQLError::Unsupported(
            "bound user function requires a logical engine session".into(),
        ));
    }
    if let (Some(binding), Some(hook)) = (binding, context.engine) {
        match evaluation {
            BuiltinEvaluation::Session => hook.require_builtin_execute(binding)?,
            BuiltinEvaluation::Admitted => {
                hook.require_builtin_execute_with_control(binding, control)?;
            }
        }
    }
    Ok(())
}

fn evaluate(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: Produced<EvaluatedArguments>,
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
    evaluation: BuiltinEvaluation,
) -> Result<Produced<Value>> {
    admit_call(binding, control, context, evaluation)?;
    let sequence = crate::catalog::builtin_routines::SequenceFunction::for_call(name, binding);
    let output = crate::catalog::builtin_routines::ValueOutput::for_call(name, binding);
    let name = binding.map_or(name, |binding| binding.name.as_ref());
    let metadata = binding.and_then(|binding| context.builtin_metadata(binding));
    let _output_scope = if evaluation == BuiltinEvaluation::Admitted {
        if metadata.map_or_else(
            || crate::semantics::sets::static_setness::builtin_call_returns_set(name, binding),
            super::super::BuiltinCallMetadata::returns_set,
        ) {
            return Err(crate::semantics::sets::placement::set_valued_call_error());
        }
        Some(super::super::temporal_output::call_scope(
            output,
            &arguments,
            context.engine,
            control,
        )?)
    } else {
        None
    };
    if let Some(binding) = binding {
        use crate::catalog::builtin_routines::AGEFunction;
        let age = AGEFunction::bound(binding.builtin_oid);
        if let Some(
            operation @ (AGEFunction::GraphID
            | AGEFunction::Map
            | AGEFunction::EmptyMap
            | AGEFunction::Cast(_)
            | AGEFunction::Index(_)
            | AGEFunction::Operator(_)),
        ) = age
        {
            let evaluated = MovedArguments::new(arguments, control)?;
            let decoded;
            let values: &[Value] = if let (AGEFunction::Cast(_), [Value::Datum(datum)]) =
                (operation, &evaluated.values[..])
            {
                decoded = super::super::datums::read_with_catalog_and_control(
                    datum,
                    context.engine,
                    control,
                )?;
                std::slice::from_ref(&*decoded)
            } else {
                &evaluated.values
            };
            return super::age::execute(operation, values, Some(binding), context.engine, control);
        }
        let session_operation = match binding.dispatch {
            Some(
                dispatch @ (FunctionDispatch::ObjectPrivilege(_) | FunctionDispatch::Backend(_)),
            ) => Some(dispatch.label()),
            _ => age.map(AGEFunction::name),
        };
        if let Some(operation) = session_operation {
            return context
                .engine
                .and_then(|hook| {
                    hook.call_bound_builtin_function_with_control(binding, &arguments, control)
                })
                .unwrap_or_else(|| {
                    Err(SQLError::Unsupported(format!(
                        "{operation} requires a logical engine session"
                    )))
                });
        }
    }
    if let Some((binding, dispatch)) =
        binding.and_then(|binding| binding.dispatch.map(|dispatch| (binding, dispatch)))
    {
        return eval_dispatched(binding, dispatch, arguments, control, context, evaluation);
    }
    let native = NativeCall {
        name,
        binding,
        sequence,
        output,
    };
    evaluate_native(native, arguments, control, context, evaluation, metadata)
}

struct NativeCall<'a> {
    name: &'a str,
    binding: Option<&'a FunctionBinding>,
    sequence: Option<crate::catalog::builtin_routines::SequenceFunction>,
    output: Option<crate::catalog::builtin_routines::ValueOutput>,
}

fn evaluate_native(
    call: NativeCall<'_>,
    arguments: Produced<EvaluatedArguments>,
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
    evaluation: BuiltinEvaluation,
    metadata: Option<&super::super::BuiltinCallMetadata>,
) -> Result<Produced<Value>> {
    let NativeCall {
        name,
        binding,
        sequence,
        output,
    } = call;
    let named = arguments.iter().any(|(name, _)| name.is_some());
    if let Some(signature) =
        DateTimeSignature::for_call(name, binding, arguments.len()).filter(|_| !named)
    {
        let evaluated = MovedArguments::new(arguments, control)?;
        return super::super::time::datetime(
            signature.operation,
            &evaluated.values,
            context.engine,
            control,
        );
    }
    let collation = FunctionBinding::selected_input_collation(binding);
    if let Some(call) =
        crate::catalog::builtin_routines::StandardFunction::native(name, binding, arguments.len())
            .filter(|_| !named)
    {
        let moved = MovedArguments::new(arguments, control)?;
        return super::super::scalar_core::standard(
            call,
            &moved.values,
            Some(context),
            collation,
            control,
        );
    }
    let selected = selected_scalar(name, binding, &arguments, control, context);
    let value = if let Some(selected) = selected {
        selected?
    } else {
        match evaluation {
            BuiltinEvaluation::Session => {
                let arguments = arguments
                    .into_uncontrolled()
                    .expect("ordinary bound arguments");
                let value = super::eval_function_call_inner(
                    name, arguments, context, false, collation, binding,
                )?;
                control.finish(value, None)?
            }
            BuiltinEvaluation::Admitted => {
                let identity =
                    crate::semantics::lowercase_function_name_with_control(name, control)?;
                let name = crate::semantics::native_routine_candidate(&identity);
                let evaluate_values = |values: &[Value]| {
                    if context.engine.is_some() {
                        if let Some(result) =
                            super::session_function(&identity, binding, values, context)
                        {
                            return Ok(control.retain_external_value(result?)?);
                        }
                    }
                    eval_scalar(
                        &identity, values, control, context, collation, sequence, output,
                    )
                };
                if named {
                    let Some(positional) = builtin_named_args(name, &arguments, control)? else {
                        return Err(super::super::diagnostics::unknown_function_error(
                            name, &arguments,
                        ));
                    };
                    evaluate_values(&positional)?
                } else {
                    let evaluated = MovedArguments::new(arguments, control)?;
                    evaluate_values(&evaluated.values)?
                }
            }
        }
    };
    super::super::BuiltinCallMetadata::coerce_result(metadata, binding, value, control)
}

pub(super) fn type_output(
    ty: &crate::ColumnType,
    value: &Value,
    context: &super::EvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if matches!(value, Value::Null) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    let (text, memory) =
        crate::result::format_postgres_text_with_control(value, ty, context.engine, control)?
            .into_parts();
    Ok(control.finish(Value::Str(text), memory)?)
}

fn selected_scalar(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: &[(Option<String>, Value)],
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
) -> Option<Result<Produced<Value>>> {
    use crate::catalog::builtin_routines::{BuiltinRoutineCatalogEntry, SessionValue};
    if let Some(result) = binding
        .and_then(FunctionBinding::sql_value)
        .and_then(|operation| super::super::current_time::clock_value(operation, Some(context)))
    {
        return Some(result.and_then(|value| Ok(control.retain_external_value(value)?)));
    }
    if let Some(value) = super::super::collation::unicode_call(
        name,
        binding,
        arguments.iter().map(|(_, value)| value),
        control,
    ) {
        return Some(value);
    }
    if let Some(operation) = crate::catalog::builtin_routines::NullCount::for_call(name, binding) {
        return Some(super::super::scalar_postgres::count_nulls(
            operation,
            arguments.iter().map(|(_, value)| value),
            control,
        ));
    }
    if context.engine.is_some() && arguments.is_empty() {
        if let Some(result) = SessionValue::for_call(name, binding)
            .and_then(|op| super::super::current_time::session_value(op, Some(context)))
        {
            return Some(result.and_then(|value| Ok(control.retain_external_value(value)?)));
        }
    }
    if let Some(value) =
        super::super::json::selected_scalar(name, binding, arguments, context.engine, control)
    {
        return Some(value);
    }
    if let [(None, value)] = arguments {
        if let Some(ty) = BuiltinRoutineCatalogEntry::type_output_for_call(name, binding) {
            return Some(type_output(ty, value, context, control));
        }
        if let Some(function) =
            crate::catalog::builtin_routines::JSONFunction::for_call(name, binding)
                .filter(|f| !f.returns_set() && f.record().is_none())
        {
            return Some(super::super::json::inspect(function, value, control));
        }
    }
    match arguments {
        [(None, value)] => crate::catalog::builtin_routines::UnaryFunction::for_call(name, binding)
            .map(|operation| super::super::scalar_math::evaluate_unary(operation, value, control)),
        [(None, left), (None, right)] => {
            use crate::catalog::builtin_routines::ArrayResult;
            if context.engine.is_some()
                && matches!(
                    ArrayResult::for_call(name, binding),
                    Some(ArrayResult::Sample)
                )
            {
                return Some(super::super::scalar_postgres::sample(left, right, control));
            }
            let integral = matches!((left, right), (Value::Int(_), Value::Int(_)));
            crate::catalog::builtin_routines::exact::ExactSignature::for_call(
                name, binding, integral,
            )
            .map(|signature| super::super::scalar_core::exact(signature, left, right, control))
        }
        _ => None,
    }
}

fn eval_dispatched(
    binding: &FunctionBinding,
    dispatch: FunctionDispatch,
    arguments: Produced<EvaluatedArguments>,
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
    evaluation: BuiltinEvaluation,
) -> Result<Produced<Value>> {
    if evaluation == BuiltinEvaluation::Session || context.engine.is_some() {
        if let Some(result) =
            super::super::random::eval_dispatched_random_function(dispatch, &arguments, context)
        {
            return Ok(control.retain_external_value(result?)?);
        }
    }
    if arguments.iter().any(|(name, _)| name.is_some()) {
        return Err(SQLError::Internal(format!(
            "bound {} expression retained a named argument",
            dispatch.label(),
        )));
    }
    let evaluated = MovedArguments::new(arguments, control)?;
    let arguments = &evaluated.values;
    if let FunctionDispatch::Enum {
        operation,
        type_oid,
    } = dispatch
    {
        return super::super::enums::enum_function_value_with_control(
            context
                .engine
                .and_then(super::super::EngineHook::enum_labels),
            operation,
            type_oid,
            arguments,
            context.enum_comparison_state(),
            control,
        );
    }
    if let Some(result) = super::super::scalar_postgres::eval_comparison_with_context(
        dispatch,
        arguments,
        control,
        context,
        binding.operator_oid(),
        binding.input_collation,
        binding.array_operator(),
    ) {
        return result;
    }
    super::super::builtin::eval_dispatched_builtin_with_control(
        binding, dispatch, arguments, control, context,
    )
}

fn eval_scalar(
    identity: &str,
    arguments: &[Value],
    control: &ProductionControl<'_>,
    context: &super::EvalContext<'_>,
    collation: u32,
    sequence: Option<crate::catalog::builtin_routines::SequenceFunction>,
    output: Option<crate::catalog::builtin_routines::ValueOutput>,
) -> Result<Produced<Value>> {
    if let Some(result) =
        super::super::scalar_postgres::eval_bound_output(output, arguments, control)
    {
        return result;
    }
    if let Some(crate::catalog::builtin_routines::ValueOutput::JSON(operation)) = output {
        if let Some(engine) = context.engine {
            let catalog = super::super::EngineValueCatalog(engine);
            let value = super::super::scalar_json::output(operation, arguments, Some(&catalog))?;
            return Ok(control.retain_external_value(value)?);
        }
    }
    if let Some(operation) = sequence {
        return super::super::scalar_dispatch::eval_sequence_function_with_control(
            operation, arguments, context, control,
        );
    }
    // Generated expressions have no session hook. An admitted SQL call retains
    // the session's functions and charges their output to this operation.
    super::super::scalar_dispatch::evaluate_with_context(
        identity,
        arguments,
        control,
        context,
        collation,
        context.engine.is_some(),
    )
}

#[cfg(test)]
mod tests;
