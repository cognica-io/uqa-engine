//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Runtime evaluation of validated SQL call arguments.

use super::evaluator::eval_scalar_inner;
use super::{ScalarEvalContext, ScalarExpr};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};
use uqa_sql::{
    ast::{FunctionBinding, FunctionDispatch},
    SQLError,
};

pub use uqa_sql::ir::{
    scalar_call_argument, scalar_call_arguments, validate_scalar_call_arguments, ScalarCallArgument,
};

type EvaluatedArguments = Vec<(Option<String>, Value)>;

pub fn eval_call_arguments(
    arguments: &[ScalarExpr],
    context: &ScalarEvalContext<'_>,
) -> Result<Vec<(Option<String>, Value)>, SQLError> {
    eval_bound_call_arguments(None, arguments, context)
}

pub(crate) fn eval_bound_call_arguments(
    binding: Option<&FunctionBinding>,
    arguments: &[ScalarExpr],
    context: &ScalarEvalContext<'_>,
) -> Result<EvaluatedArguments, SQLError> {
    eval_call_arguments_with_control(
        binding,
        arguments,
        context,
        &ProductionControl::uncontrolled(),
    )
    .map(|arguments| {
        arguments
            .into_uncontrolled()
            .expect("ordinary evaluated call arguments")
    })
}

fn eval_call_arguments_with_control(
    binding: Option<&FunctionBinding>,
    arguments: &[ScalarExpr],
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<EvaluatedArguments>, SQLError> {
    let decoded = uqa_sql::ir::scalar_call_arguments_with_control(arguments, control)?;
    if let Some(invocation) = binding.and_then(|binding| binding.invocation.as_deref()) {
        let positions = &invocation.argument_positions;
        if !positions.is_sorted() {
            return evaluate_named(&decoded, positions, context, control);
        }
    }
    evaluate_arguments(
        decoded.iter().map(|arg| (arg.name, arg.value)),
        context,
        control,
    )
}

/// `PostgreSQL` evaluates named arguments by parameter index. The invocation's
/// conversions and source types remain indexed by the written argument, so
/// move the results back to those slots before dispatch. Equal parameter
/// indices retain the order of expanded variadic arguments.
fn evaluate_named(
    decoded: &[ScalarCallArgument<'_>],
    positions: &[usize],
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<EvaluatedArguments>, SQLError> {
    if positions.len() != decoded.len() {
        return Err(SQLError::Internal(
            "invalid bound argument positions".into(),
        ));
    }
    let mut order = ProductionVec::new(*control);
    order.reserve(positions.len())?;
    for index in 0..positions.len() {
        order.push_copy(index)?;
    }
    let order = order.as_mut_slice();
    order.sort_unstable_by_key(|&index| (positions[index], index));
    let (mut values, memory) = evaluate_arguments(
        order
            .iter()
            .map(|&index| (decoded[index].name, decoded[index].value)),
        context,
        control,
    )?
    .into_parts();
    for slot in 0..order.len() {
        while order[slot] != slot {
            control.check()?;
            let destination = order[slot];
            values.swap(slot, destination);
            order.swap(slot, destination);
        }
    }
    Ok(control.finish(values, memory)?)
}

/// Evaluate the selected call's operands. Typed text routines consume their original variadic array and element type together.
pub(super) fn eval_function_arguments(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: &[ScalarExpr],
    positional: bool,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<EvaluatedArguments>>, SQLError> {
    if positional {
        return evaluate_arguments(
            arguments.iter().map(|argument| (None, argument)),
            context,
            control,
        )
        .map(Some);
    }
    let evaluated = eval_call_arguments_with_control(binding, arguments, context, control)?;
    if binding.is_some_and(|binding| {
        !binding.builtin || matches!(binding.dispatch, Some(FunctionDispatch::TextOutput(_)))
    }) {
        return Ok(Some(evaluated));
    }
    expand_variadic_any_arguments(name, binding, arguments, evaluated, control)
}

fn evaluate_arguments<'a>(
    arguments: impl ExactSizeIterator<Item = (Option<&'a str>, &'a ScalarExpr)>,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<EvaluatedArguments>, SQLError> {
    let mut output = ProductionVec::new(*control);
    output.reserve(arguments.len())?;
    for (name, expression) in arguments {
        let name = name.map(|name| control.copy_text(name)).transpose()?;
        let value = eval_scalar_inner(expression, context, control)?;
        let (value, value_memory) = value.into_parts();
        let (name, name_memory) = name.map_or_else(
            || (None, control.empty_reservation()),
            |name| {
                let (name, memory) = name.into_parts();
                (Some(name), memory)
            },
        );
        output.push_produced(
            control.finish((name, value), control.combine(name_memory, value_memory))?,
        )?;
    }
    output.finish().map_err(Into::into)
}

/// Expand an explicit `VARIADIC` array passed to a `VARIADIC "any"` built-in into separately admitted values. `None` means a NULL array, for which the function returns NULL.
fn expand_variadic_any_arguments(
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: &[ScalarExpr],
    evaluated: Produced<EvaluatedArguments>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<EvaluatedArguments>>, SQLError> {
    let explicit_variadic = arguments
        .last()
        .and_then(|argument| uqa_sql::scalar_call_argument(argument).ok())
        .is_some_and(|argument| argument.explicit_variadic);
    if !explicit_variadic {
        return Ok(Some(evaluated));
    }
    let (values, _) = evaluated.into_parts();
    let expanded = match uqa_sql::expr::variadic_any::expand_selected(name, binding, values)? {
        uqa_sql::expr::variadic_any::VariadicAnyArguments::Arguments(values) => values,
        uqa_sql::expr::variadic_any::VariadicAnyArguments::NullResult => return Ok(None),
    };
    let mut output = ProductionVec::new(*control);
    output.reserve(expanded.len())?;
    for (name, value) in expanded {
        let name = name.map(|name| control.copy_text(&name)).transpose()?;
        let (name, name_memory) = name.map_or_else(
            || (None, control.empty_reservation()),
            |name| {
                let (name, memory) = name.into_parts();
                (Some(name), memory)
            },
        );
        let (value, value_memory) = control.copy_value(&value)?.into_parts();
        output.push_produced(
            control.finish((name, value), control.combine(name_memory, value_memory))?,
        )?;
    }
    Ok(Some(output.finish()?))
}
