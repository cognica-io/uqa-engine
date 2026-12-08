//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Numeric operator selection retains its argument container and uses the shared borrowed matcher.

use super::{NumericOperator, NumericOperatorTypes};
use crate::{
    type_resolution::{
        common::base_type,
        operators::{resolution, volatility},
        overload_resolution::select_local_builtin_with_control,
        BuiltinFunctionOverload,
    },
    ColumnType, SQLError,
};
use uqa_core::memory::{BudgetedVec, Produced, ProductionControl, ProductionVec};

/// Select from the existing numeric operator catalog with admitted argument, candidate and result ownership.
pub fn numeric_operator_types_with_control(
    operator: NumericOperator,
    arguments: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<NumericOperatorTypes>, SQLError> {
    control.check()?;
    if arguments.len() != operator.arity() {
        return Err(SQLError::Internal(format!(
            "operator {} expects {} operands, got {}",
            operator.symbol(),
            operator.arity(),
            arguments.len()
        )));
    }
    if let [left, right] = arguments {
        return binary_operator_types(operator.symbol(), left.as_ref(), right.as_ref(), control);
    }
    prefix_operator_types(operator, arguments[0].as_ref(), control)
}

pub(super) fn binary_operator_types(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<NumericOperatorTypes>, SQLError> {
    let types = resolution::named_binary_operator_types_with_control(name, left, right, control)?;
    let entry = volatility::named_binary_operator_catalog_entry_with_control(
        name,
        [&types[0], &types[1]],
        control,
    )?;
    let values = argument_buffer(2, control)?;
    // The complete two-slot buffer is already admitted. Moving the selected type fields into it performs no allocation or fallible operation before the final composite owner is constructed.
    let (mut values, values_memory) = values.into_parts();
    let ([left, right, result], type_memory) = types.into_parts();
    values.push(left);
    values.push(right);
    control
        .finish(
            NumericOperatorTypes {
                arguments: values,
                result,
                oid: entry.oid,
                function_oid: entry.function_oid,
            },
            control.combine(values_memory, type_memory),
        )
        .map_err(Into::into)
}

fn prefix_operator_types(
    operator: NumericOperator,
    argument: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<NumericOperatorTypes>, SQLError> {
    let argument = argument
        .map(|ty| base_type(ty).without_type_modifiers_with_control(control))
        .transpose()?;
    let (argument, memory) = argument.map_or_else(
        || (None, control.empty_reservation()),
        |argument| {
            let (argument, memory) = argument.into_parts();
            (Some(argument), memory)
        },
    );
    let argument = control.finish([argument], memory)?;
    let mut candidates = ProductionVec::new(*control);
    for candidate in super::super::catalog::prefix(operator.symbol()) {
        control.check()?;
        if let (Some(input), Some(output)) = (
            resolution::catalog_type_with_control(candidate.right.catalog_name(), control)?,
            resolution::catalog_type_with_control(candidate.result.catalog_name(), control)?,
        ) {
            candidates.push_produced(prefix_candidate(candidate.name, input, output, control)?)?;
        }
    }
    let candidates = candidates.finish()?;
    let selected = select_local_builtin_with_control(
        operator.symbol(),
        None,
        &[None],
        &*argument,
        &candidates,
        control,
    )
    .map_err(|error| {
        if matches!(error.sqlstate(), Some("53200" | "57014")) {
            return error;
        }
        let ambiguous = error.sqlstate() == Some("42725");
        SQLError::Routine {
            sqlstate: if ambiguous { "42725" } else { "42883" }.into(),
            message: format!(
                "operator {}: {} {}",
                if ambiguous {
                    "is not unique"
                } else {
                    "does not exist"
                },
                operator.symbol(),
                argument[0]
                    .as_ref()
                    .map_or_else(|| "unknown".into(), ColumnType::sql_name)
            ),
        }
    })?;
    let operand = &selected.builtin.argument_types[0];
    let result = &selected.builtin.return_type;
    let oid = crate::catalog::type_metadata::pg_type_oid(operand);
    let op = super::super::catalog::prefix(operator.symbol())
        .find(|op| i64::from(op.right as u32) == oid)
        .expect("selected prefix operator identity");
    let (oid, function_oid) = (i64::from(op.oid), i64::from(op.function));
    let mut values = ProductionVec::new(*control);
    values.reserve(1)?;
    values.push_produced(operand.clone_with_control(control)?)?;
    let values = values.finish()?;
    let result = result.clone_with_control(control)?;
    let (arguments, arguments_memory) = values.into_parts();
    let (result, result_memory) = result.into_parts();
    control
        .finish(
            NumericOperatorTypes {
                arguments,
                result,
                oid,
                function_oid,
            },
            control.combine(arguments_memory, result_memory),
        )
        .map_err(Into::into)
}

fn prefix_candidate(
    name: &str,
    ty: Produced<ColumnType>,
    result: Produced<ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Produced<BuiltinFunctionOverload>, SQLError> {
    let name = control.copy_text(name)?;
    let mut names = ProductionVec::new(*control);
    names.push_produced(control.finish(None, control.empty_reservation())?)?;
    let names = names.finish()?;
    let mut types = ProductionVec::new(*control);
    types.push_produced(ty)?;
    let types = types.finish()?;
    let (name, name_memory) = name.into_parts();
    let (argument_names, labels_memory) = names.into_parts();
    let (argument_types, types_memory) = types.into_parts();
    let (return_type, result_memory) = result.into_parts();
    control
        .finish(
            BuiltinFunctionOverload {
                oid: None,
                dispatch: None,
                variadic: false,
                name,
                argument_names,
                argument_types,
                default_arguments: 0,
                return_type,
            },
            control.combine(
                control.combine(name_memory, labels_memory),
                control.combine(types_memory, result_memory),
            ),
        )
        .map_err(Into::into)
}

fn argument_buffer(
    count: usize,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<ColumnType>>, SQLError> {
    control.check()?;
    match control.budget() {
        Some(budget) => {
            let mut values = BudgetedVec::new(budget);
            values.reserve(count)?;
            let (values, memory) = values.into_parts();
            control.finish(values, Some(memory)).map_err(Into::into)
        }
        None => control
            .finish(Vec::with_capacity(count), None)
            .map_err(Into::into),
    }
}

#[cfg(test)]
mod tests;
