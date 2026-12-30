//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static EXECUTE argument shape, assignment compatibility, and safe constant evaluation.

use super::error;
use crate::{ast::FunctionVolatility, plan::ExpressionPlan, ColumnType, SQLError, ScalarExpr};

pub struct ArgumentValidationContext<'a> {
    pub aggregates: &'a dyn crate::plan::AggregateClassifier,
    pub volatility: &'a dyn crate::semantics::volatility::VolatilityCatalog,
    pub cast_type: &'a dyn Fn(&str) -> Option<ColumnType>,
    /// Routine metadata that classifies set-returning calls among the arguments.
    pub routines: &'a dyn crate::routines::RoutineResolution,
    /// Values visible to this binding operation. SQL EXECUTE has no outer parameter scope.
    pub parameters: &'a [crate::SQLParam],
}

pub fn validate_assignment_type(
    index: usize,
    source: &ColumnType,
    target: &ColumnType,
) -> Result<(), SQLError> {
    if !crate::assignment_type_compatible(source, target) {
        return Err(error(
            "42804",
            format!(
                "parameter ${} of type {} cannot be coerced to the expected type {}",
                index + 1,
                source.sql_name(),
                target.sql_name()
            ),
        ));
    }
    Ok(())
}

pub fn parameter_base_type(mut ty: &ColumnType) -> &ColumnType {
    while let ColumnType::Domain { base, .. } = ty {
        ty = base;
    }
    ty
}

pub fn contains_domain(ty: &ColumnType) -> bool {
    match ty {
        ColumnType::Domain { .. } => true,
        ColumnType::Array(element) => contains_domain(element),
        _ => false,
    }
}

pub fn immutable_argument(
    context: &ArgumentValidationContext<'_>,
    expression: &ScalarExpr,
) -> bool {
    let mut immutable = true;
    expression.visit(&mut |expression| match expression {
        ScalarExpr::Param(_)
        | ScalarExpr::Column(_)
        | ScalarExpr::QualifiedColumn { .. }
        | ScalarExpr::InternalColumn(_)
        | ScalarExpr::Position(_) => immutable = false,
        ScalarExpr::Func {
            name,
            binding,
            args,
            ..
        } => {
            immutable &= crate::semantics::volatility::function_volatility_with_binding(
                context.volatility,
                name,
                binding.as_ref(),
                args.len(),
            ) == FunctionVolatility::Immutable;
        }
        ScalarExpr::Cast { ty, .. } => {
            immutable &= !(context.cast_type)(ty)
                .as_ref()
                .is_some_and(contains_domain);
        }
        _ => {}
    });
    immutable
}

pub fn validate_argument(
    aggregates: &dyn crate::plan::AggregateClassifier,
    argument: &ExpressionPlan,
) -> Result<(), SQLError> {
    reject_argument_subquery(argument)?;
    use crate::semantics::sets::placement::SetPlacement;
    let placement = SetPlacement::ExecuteParameter;
    argument.scalar.try_visit_post(&mut |node| match node {
        ScalarExpr::WindowCall { name, .. } => placement
            .admit_window()
            .map_err(|error| error.at_position(name.position())),
        ScalarExpr::Func { name, .. }
            if crate::semantics::aggregates::is_aggregate(aggregates, node) =>
        {
            placement
                .admit_aggregate()
                .map_err(|error| error.at_position(name.position()))
        }
        _ => Ok(()),
    })
}

pub fn reject_argument_subquery(argument: &ExpressionPlan) -> Result<(), SQLError> {
    if !argument.subqueries.is_empty() {
        return Err(error("0A000", "cannot use subquery in EXECUTE parameter"));
    }
    Ok(())
}

/// Reject a set-returning call in an argument, as `EvaluateParams` analyzes each argument as an EXECUTE parameter expression.
pub fn reject_set_argument(
    context: &ArgumentValidationContext<'_>,
    argument: &ExpressionPlan,
) -> Result<(), SQLError> {
    if crate::semantics::sets::validation::expression_may_return_set(
        context.routines,
        context.routines,
        &argument.scalar,
        &crate::RowSchema::default(),
        context.parameters,
    )? {
        crate::semantics::sets::placement::SetPlacement::ExecuteParameter.admit(true)?;
    }
    Ok(())
}
