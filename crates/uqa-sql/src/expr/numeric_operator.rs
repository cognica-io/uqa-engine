//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scalar numeric operators share typed SQL overloads and existing arithmetic kernels.

use crate::ast::{ColumnType, Expr, FunctionBinding, NumericOperator};
use crate::type_resolution::OperatorCall;
use crate::{RowSchema, SQLError};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

use super::{eval, EvalContext, Result};

#[cfg(test)]
mod tests;

pub fn eval_numeric_operator(
    operator: NumericOperator,
    arguments: &[Value],
    types: &[Option<ColumnType>],
) -> Result<Value> {
    eval_numeric_operator_with_control(
        operator,
        arguments,
        types,
        &ProductionControl::uncontrolled(),
    )
    .map(|value| {
        value
            .into_uncontrolled()
            .expect("ordinary numeric result has no reservation")
    })
}

/// Evaluate the existing selected numeric overload while casts, type names and intermediate values remain owned by the original allowance.
pub fn eval_numeric_operator_with_control(
    operator: NumericOperator,
    arguments: &[Value],
    types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    eval_numeric_operator_with_resolution(operator, arguments, types, control)
        .map(|(value, _)| value)
}

mod bitwise;
mod resolved;
pub use resolved::ResolvedNumericOperator;

/// Evaluate before retaining an immutable builtin numeric selection. Unknown, domain and other catalog-defined operands preserve their original conversion path.
pub fn eval_numeric_operator_with_resolution(
    operator: NumericOperator,
    arguments: &[Value],
    types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<(Produced<Value>, Option<ResolvedNumericOperator>)> {
    evaluate_with_resolution(operator.into(), arguments, types, control)
}

fn evaluate_with_resolution(
    operator: OperatorCall,
    arguments: &[Value],
    types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<(Produced<Value>, Option<ResolvedNumericOperator>)> {
    control.check()?;
    if arguments.len() != types.len() {
        return Err(SQLError::Internal(
            "operator operand/type count differs".into(),
        ));
    }
    let selected = operator.types(types, None, control)?;
    let dispatch = operator.dispatch(&selected, control)?;
    if let OperatorCall::Numeric(numeric) = operator {
        if let Some(resolved) = ResolvedNumericOperator::from_selection(numeric, types, &selected) {
            return resolved
                .evaluate(arguments, control)
                .map(|value| (value, Some(resolved)));
        }
    }
    let mut converted = ProductionVec::new(*control);
    converted.reserve(arguments.len())?;
    for ((value, source), target) in arguments.iter().zip(types).zip(&selected.arguments) {
        let target = target.sql_name_with_control(control)?;
        let source = source
            .as_ref()
            .map(|ty| ty.sql_name_with_control(control))
            .transpose()?;
        converted.push_produced(super::cast_value_from_with_control(
            value,
            &target,
            source.as_deref().map(String::as_str),
            control,
        )?)?;
    }
    let arguments = converted.finish()?;
    if arguments.iter().any(|value| matches!(value, Value::Null)) {
        return Ok((
            control.finish(Value::Null, control.empty_reservation())?,
            None,
        ));
    }
    if let Some(crate::ast::FunctionDispatch::OperatorProcedure(oid)) = dispatch {
        let binding = FunctionBinding::dispatched_with_control(
            crate::ast::FunctionDispatch::OperatorProcedure(oid),
            control,
        )?;
        let context = EvalContext::new(None, &[]);
        return eval_procedure(oid, &binding, &arguments, &context, control)
            .map(|value| (value, None));
    }
    if let Some(crate::ast::FunctionDispatch::Range {
        operation,
        subtype,
        multirange,
    }) = dispatch
    {
        return super::scalar_range::eval_dispatched_range_function_with_control(
            operation, subtype, multirange, &arguments, control,
        )
        .map(|value| (value, None));
    }
    let OperatorCall::Numeric(operator) = operator else {
        return Err(SQLError::Internal(
            "missing selected binary implementation".into(),
        ));
    };
    finish_numeric(operator, &arguments, &selected.result, control).map(|value| (value, None))
}

fn finish_numeric(
    operator: NumericOperator,
    arguments: &[Value],
    result: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let value = evaluate_converted(operator, arguments, result, control)?;
    let target = result.sql_name_with_control(control)?;
    super::cast_value_from_with_control(&value, &target, None, control)
}

/// Evaluate a selected bootstrap procedure through the same typed operation as its operator.
pub(super) fn eval_procedure(
    oid: std::num::NonZeroU32,
    binding: &FunctionBinding,
    arguments: &[Value],
    context: &EvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use crate::catalog::operators::{procedure, Kernel, Procedure};
    let selected =
        procedure(oid).ok_or_else(|| SQLError::Internal("missing operator procedure".into()))?;
    if selected.entry().strict
        && arguments
            .iter()
            .any(|argument| matches!(argument, Value::Null))
    {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    let (op, kernel) = match *selected {
        Procedure::Operator { operator, kernel } => (operator, kernel),
        Procedure::IntegerComparison { difference, .. } => {
            let [Value::Int(left), Value::Int(right)] = arguments else {
                return Err(SQLError::Internal(
                    "invalid integer comparison inputs".into(),
                ));
            };
            let result = if difference {
                left - right
            } else {
                left.cmp(right) as i64
            };
            return Ok(control.finish(Value::Int(result), control.empty_reservation())?);
        }
    };
    let result = selected
        .result_type(
            binding,
            context.engine.and_then(super::EngineHook::enum_labels),
            control,
        )?
        .ok_or_else(|| SQLError::Internal("missing operator result type".into()))?;
    match (kernel, arguments) {
        (Kernel::Binary(binary), [left, right]) => {
            super::binary::eval_typed_binary_values_with_engine(
                binary.with_input_collation(binding.input_collation),
                left,
                right,
                super::IntegerWidth::for_scalar(&result),
                context.engine,
                control,
                |_| {
                    if selected.returns_operand_type() {
                        Ok(Some(result.clone_with_control(control)?))
                    } else {
                        Ok(None)
                    }
                },
            )
        }
        (Kernel::TextSearch, [Value::Str(left), Value::Str(right)]) => {
            let (vector, query) = if op.left == crate::catalog::operators::OperandType::TSVector {
                (left, right)
            } else {
                (right, left)
            };
            let matched = crate::tsvector::query::matches(vector, query, control)?;
            Ok(control.finish(Value::Bool(matched), control.empty_reservation())?)
        }
        (Kernel::Network(operation), [left, right]) => {
            super::casting::inet::predicate(operation, left, right, control)
        }
        (Kernel::JSONPath(op), values) => super::json::path_positional(op, true, values, control),
        (Kernel::JSONExists(operation), values) => super::json::exists(operation, values, control),
        (Kernel::Negate, [value]) => {
            super::casting::negate_value_with_control(value, Some(op.right.catalog_name()), control)
        }
        (Kernel::Numeric(operation), values) if operation.arity() == values.len() => {
            finish_numeric(operation, values, &result, control)
        }
        _ => Err(SQLError::Internal(
            "operator procedure argument count".into(),
        )),
    }
}

fn evaluate_converted(
    operator: NumericOperator,
    arguments: &[Value],
    result: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if arguments.iter().any(|value| matches!(value, Value::Null)) {
        return Ok(control.finish(Value::Null, control.empty_reservation())?);
    }
    if operator == NumericOperator::Plus {
        return Ok(control.copy_value(&arguments[0])?);
    }
    let name = match operator {
        NumericOperator::Modulo => "mod",
        NumericOperator::Power => "power",
        NumericOperator::SquareRoot => "sqrt",
        NumericOperator::CubeRoot => "cbrt",
        NumericOperator::Absolute => "abs",
        NumericOperator::Plus => unreachable!("unary plus copied its selected operand"),
        NumericOperator::BitAnd
        | NumericOperator::BitOr
        | NumericOperator::BitXor
        | NumericOperator::BitNot
        | NumericOperator::ShiftLeft
        | NumericOperator::ShiftRight => {
            return match result {
                ColumnType::Bit(_) => {
                    super::bit_string::operators::evaluate(operator, arguments, control)
                }
                _ => bitwise::evaluate(operator, arguments, result, control),
            }
        }
    };
    super::scalar_core::eval_core_functions_with_control(name, arguments, control)
        .or_else(|| super::scalar_math::eval_math_functions_with_control(name, arguments, control))
        .expect("numeric syntax selects an existing numeric function")
}

pub(super) fn eval_ast_operator(
    operator: OperatorCall,
    binding: &FunctionBinding,
    arguments: &[Expr],
    context: &EvalContext<'_>,
) -> Result<Value> {
    let values = arguments
        .iter()
        .map(|arg| eval(arg, context))
        .collect::<Result<Vec<_>>>()?;
    let types = if binding.argument_types.is_empty() {
        arguments
            .iter()
            .zip(&values)
            .map(|(arg, value)| {
                let scalar = crate::plan::ExpressionPlan::lower(arg.clone()).scalar;
                let ty = crate::common_context_expression_type(
                    &scalar,
                    &RowSchema::default(),
                    context.params,
                    None,
                )?;
                Ok(ty.or_else(|| {
                    (!matches!(arg, Expr::Literal(Value::Str(_) | Value::Null)))
                        .then(|| crate::type_resolution::value_type(value))
                        .flatten()
                }))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        binding
            .argument_types
            .iter()
            .map(|name| ColumnType::from_sql_name(name).map(Some))
            .collect::<Result<Vec<_>>>()?
    };
    let (value, _) = evaluate_with_resolution(
        operator,
        &values,
        &types,
        &ProductionControl::uncontrolled(),
    )?;
    Ok(value.into_uncontrolled().expect("ordinary operator result"))
}

pub(super) fn eval_bound_operator_with_control(
    binding: &FunctionBinding,
    arguments: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let operator = OperatorCall::from_dispatch(&binding.name, binding.dispatch)?
        .expect("structural operator binding");
    let mut types = ProductionVec::new(*control);
    if binding.argument_types.is_empty() {
        types.reserve(arguments.len())?;
        for value in arguments {
            let ty = crate::type_resolution::value_type_with_control(value, control)?;
            let (ty, memory) = ty.map_or_else(
                || (None, control.empty_reservation()),
                |ty| {
                    let (ty, memory) = ty.into_parts();
                    (Some(ty), memory)
                },
            );
            types.push_produced(control.finish(ty, memory)?)?;
        }
    } else {
        types.reserve(binding.argument_types.len())?;
        for name in &binding.argument_types {
            let (ty, memory) = ColumnType::from_sql_name_with_control(name, control)?.into_parts();
            types.push_produced(control.finish(Some(ty), memory)?)?;
        }
    }
    let types = types.finish()?;
    evaluate_with_resolution(operator, arguments, &types, control).map(|(value, _)| value)
}

#[cfg(test)]
mod production_tests;
