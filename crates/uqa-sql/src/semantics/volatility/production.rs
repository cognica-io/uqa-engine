//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog-aware mutability decisions borrow metadata and admit only normalization scratch.

use super::{FunctionBinding, FunctionVolatility, SQLError, ScalarExpr, VolatilityCatalog};
use crate::semantics::functions::lowercase_function_name_with_control;
use uqa_core::memory::ProductionControl;

pub fn builtin_function_volatility_with_control(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
    control: &ProductionControl<'_>,
) -> Result<FunctionVolatility, SQLError> {
    let name = lowercase_function_name_with_control(name, control)?;
    Ok(super::normalized_builtin_volatility(
        &name,
        binding,
        argument_count,
    ))
}

pub fn function_volatility_with_binding_and_control(
    catalog: &dyn VolatilityCatalog,
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_count: usize,
    control: &ProductionControl<'_>,
) -> Result<FunctionVolatility, SQLError> {
    let identity = lowercase_function_name_with_control(name, control)?;
    let builtin = super::normalized_builtin_volatility(&identity, binding, argument_count);
    if super::is_intrinsic_scalar_syntax(binding) || builtin == FunctionVolatility::Volatile {
        return Ok(builtin);
    }
    if let Some(volatility) = catalog.host_function_volatility(&identity) {
        return Ok(volatility);
    }
    if let Some(volatility) =
        catalog.routine_volatility_with_control(&identity, binding, control)?
    {
        return Ok(volatility);
    }
    control.check()?;
    Ok(builtin)
}

pub(super) fn strongest(volatilities: &[FunctionVolatility]) -> FunctionVolatility {
    if volatilities.contains(&FunctionVolatility::Volatile) {
        FunctionVolatility::Volatile
    } else if volatilities.contains(&FunctionVolatility::Stable) {
        FunctionVolatility::Stable
    } else {
        FunctionVolatility::Immutable
    }
}

pub fn scalar_calls_are_volatile_with_control(
    catalog: &dyn VolatilityCatalog,
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    expression_contains_volatile_with_control(catalog, expression, false, control)
}

pub fn expr_contains_volatile_function_with_control(
    catalog: &dyn VolatilityCatalog,
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    expression_contains_volatile_with_control(catalog, expression, true, control)
}

pub(super) fn expression_contains_volatile_with_control(
    catalog: &dyn VolatilityCatalog,
    expression: &ScalarExpr,
    conservative_subqueries: bool,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    contains_volatile_call(catalog, expression, conservative_subqueries, None, control)
}

/// A COPY default may advance a sequence while rows are buffered. Other volatile calls must see earlier inserts.
pub fn copy_default_needs_visible_inserts(
    catalog: &dyn VolatilityCatalog,
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let sequence_next = crate::catalog::builtin_routines::NEXTVAL
        .identity()
        .nonzero_oid();
    contains_volatile_call(catalog, expression, true, Some(sequence_next), control)
}

fn contains_volatile_call(
    catalog: &dyn VolatilityCatalog,
    expression: &ScalarExpr,
    conservative_subqueries: bool,
    permitted_volatile: Option<std::num::NonZeroU32>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    expression.try_any_node(|part| {
        control.check()?;
        Ok(match part {
            ScalarExpr::Func {
                binding: Some(binding),
                ..
            } if permitted_volatile.is_some_and(|oid| binding.builtin_oid == Some(oid)) => false,
            ScalarExpr::Func {
                name,
                binding,
                args,
                ..
            } => {
                function_volatility_with_binding_and_control(
                    catalog,
                    name,
                    binding.as_ref(),
                    args.len(),
                    control,
                )? == FunctionVolatility::Volatile
            }
            ScalarExpr::WindowCall { name, args, .. } => {
                function_volatility_with_binding_and_control(
                    catalog,
                    name,
                    None,
                    args.len(),
                    control,
                )? == FunctionVolatility::Volatile
            }
            ScalarExpr::ScalarSubquery(_)
            | ScalarExpr::ArraySubquery(_)
            | ScalarExpr::Exists { .. }
            | ScalarExpr::InSubquery { .. }
            | ScalarExpr::QuantifiedSubquery { .. } => conservative_subqueries,
            _ => false,
        })
    })
}

mod queries;
#[cfg(test)]
mod tests;
pub use queries::{
    plan_ref_contains_volatile_function_with_control,
    query_contains_volatile_function_with_control,
    scalar_in_scope_contains_volatile_function_with_control,
    select_contains_volatile_function_with_control,
    unified_plan_contains_volatile_function_with_control,
};
