//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Volatility and duplication eligibility retain only admitted observation scratch.

use super::{
    rank, FunctionVolatility, Properties, RoutineInliningContext, RowSchema, SQLError, SQLParam,
    ScalarExpr,
};
use crate::{
    ast::FunctionBinding,
    catalog::{builtin_routines::BuiltinRoutineCatalogEntry, languages::RoutineLanguage},
    routines::{RoutineResolution, SQLRoutine},
    ColumnType,
};
use uqa_core::memory::ProductionControl;

pub(in crate::routines::inlining) fn can_duplicate_with_control(
    context: &RoutineInliningContext<'_>,
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let properties = inspect_with_control(
        context,
        expression,
        &[],
        &RowSchema::empty_with_control(control)?,
        control,
    )?;
    Ok(!properties.subquery
        && properties.cost <= super::EXPENSIVE_COST
        && properties.volatility != FunctionVolatility::Volatile)
}

pub(in crate::routines::inlining) fn inspect_with_control(
    context: &RoutineInliningContext<'_>,
    expression: &ScalarExpr,
    parameters: &[SQLParam],
    schema: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Properties, SQLError> {
    control.check()?;
    let mut properties = Properties {
        volatility: FunctionVolatility::Immutable,
        nonstrict: false,
        subquery: false,
        set_returning: false,
        cost: 0.0,
    };
    observe(expression, control, |node| {
        inspect_node(context, node, parameters, schema, &mut properties, control)
    })?;
    Ok(properties)
}

fn observe(
    expression: &ScalarExpr,
    control: &ProductionControl<'_>,
    mut observe_node: impl FnMut(&ScalarExpr) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    use crate::ir::{
        children::Scope,
        observation::{self, Decision},
    };
    crate::catalog::work::inline(observation::visit_in(
        expression,
        control,
        &mut (),
        Scope::Complete,
        &mut |node| {
            observe_node(node)?;
            Ok(Decision::Descend)
        },
    ))?;
    Ok(())
}

/// Count evaluation in operator units. A projected scalar charges its surviving
/// operations once per output row. Binding has already selected each overload.
pub fn evaluation_cost_with_control(
    expression: &ScalarExpr,
    routines: Option<&dyn RoutineResolution>,
    control: &ProductionControl<'_>,
) -> Result<f64, SQLError> {
    let mut units = 0.0;
    observe(expression, control, |node| {
        units += match node {
            ScalarExpr::Func { name, binding, .. } => {
                Call::resolve(routines, name, binding.as_ref(), control)?.units()
            }
            ScalarExpr::Cast { .. } => 1.0,
            _ => operator_units(node),
        };
        Ok(())
    })?;
    Ok(units)
}

fn operator_units(node: &ScalarExpr) -> f64 {
    match node {
        ScalarExpr::InList { list, .. } if list.len() > 1 => list.len() as f64 * 0.5,
        ScalarExpr::Binary { .. } | ScalarExpr::UnaryMinus(_) | ScalarExpr::InList { .. } => 1.0,
        ScalarExpr::Between { .. } => 2.0,

        _ => 0.0,
    }
}

enum Call {
    User(SQLRoutine),
    Builtin(&'static BuiltinRoutineCatalogEntry),
    Default(RoutineLanguage),
}

impl Call {
    fn resolve(
        routines: Option<&dyn RoutineResolution>,
        name: &str,
        binding: Option<&FunctionBinding>,
        control: &ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        if let Some(binding) = binding {
            if let Some(builtin) = binding.builtin_oid.and_then(|oid| {
                crate::catalog::builtin_routines::selected_routine_by_oid(i64::from(oid.get()))
            }) {
                return Ok(Self::Builtin(builtin));
            }
            if let Some(routines) = routines {
                if let Some(function) = crate::routines::selected_bound_function_with_control(
                    routines, binding, control,
                )? {
                    return Ok(Self::User(function));
                }
            }
        }
        if let Some(routines) = routines {
            if binding.is_none() && routines.has_untyped_function_with_control(name, control)? {
                return Ok(Self::Default(RoutineLanguage::SQL));
            }
        }
        Ok(Self::Default(RoutineLanguage::Internal))
    }

    fn units(&self) -> f64 {
        match self {
            Self::Builtin(routine) => routine.cost(),
            Self::User(function) => f64::from(function.def.execution_cost()),
            Self::Default(language) => f64::from(language.default_cost()),
        }
    }
}

fn inspect_node(
    context: &RoutineInliningContext<'_>,
    expression: &ScalarExpr,
    parameters: &[SQLParam],
    schema: &RowSchema,
    properties: &mut Properties,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    use super::super::operators;
    control.check()?;
    let mut volatility = FunctionVolatility::Immutable;
    match expression {
        ScalarExpr::Func {
            name,
            binding,
            args,
            ..
        } => {
            volatility = inspect_call(
                context,
                name,
                binding.as_ref(),
                args,
                parameters,
                schema,
                properties,
                control,
            )?;
        }
        ScalarExpr::Cast { expr, ty, .. } => {
            let target = context
                .types
                .resolve_catalog_column_type_name_with_control(ty, control)?;
            let source = operators::optional_type(context, expr, parameters, schema, control)?;
            volatility = match source.as_ref() {
                Some(source) => {
                    crate::type_resolution::cast_volatility_with_control(source, &target, control)?
                }
                None => FunctionVolatility::Stable,
            };
            properties.nonstrict |= matches!(*target, ColumnType::Domain { .. });
            if source.as_deref() != Some(&*target) {
                properties.cost += 1.0;
            }
        }
        ScalarExpr::ScalarSubquery(_)
        | ScalarExpr::ArraySubquery(_)
        | ScalarExpr::Exists { .. }
        | ScalarExpr::InSubquery { .. }
        | ScalarExpr::QuantifiedSubquery { .. } => {
            properties.subquery = true;
            properties.nonstrict = true;
        }
        ScalarExpr::WindowCall { .. } => {
            properties.set_returning = true;
            properties.nonstrict = true;
        }
        ScalarExpr::Array(_)
        | ScalarExpr::Row(_)
        | ScalarExpr::CompositeRow { .. }
        | ScalarExpr::And(_)
        | ScalarExpr::Or(_)
        | ScalarExpr::IsNull { .. }
        | ScalarExpr::Case { .. } => properties.nonstrict = true,
        ScalarExpr::Binary { op, lhs, rhs } => {
            volatility = operators::volatility_with_control(
                context, *op, lhs, rhs, parameters, schema, control,
            )?;
        }
        ScalarExpr::Between { expr, low, high } => {
            properties.nonstrict = true;
            volatility = operators::comparisons_with_control(
                context,
                crate::ast::BinaryOp::LessEqual,
                [
                    (low.as_ref(), expr.as_ref()),
                    (expr.as_ref(), high.as_ref()),
                ],
                parameters,
                schema,
                control,
            )?;
        }
        ScalarExpr::InList { expr, list, .. } => {
            properties.nonstrict |= list.len() > 1;
            volatility = operators::comparisons_with_control(
                context,
                crate::ast::BinaryOp::Equal,
                list.iter().map(|item| (expr.as_ref(), item)),
                parameters,
                schema,
                control,
            )?;
        }
        _ => {}
    }
    properties.cost += operator_units(expression);
    if rank(volatility) > rank(properties.volatility) {
        properties.volatility = volatility;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "routine properties require both the call scope and the independently borrowed production control"
)]
fn inspect_call(
    context: &RoutineInliningContext<'_>,
    name: &str,
    binding: Option<&FunctionBinding>,
    arguments: &[ScalarExpr],
    parameters: &[SQLParam],
    schema: &RowSchema,
    properties: &mut Properties,
    control: &ProductionControl<'_>,
) -> Result<FunctionVolatility, SQLError> {
    let arity = arguments.len();
    let call = Call::resolve(Some(context.routines), name, binding, control)?;
    properties.cost += call.units();
    if let Call::User(function) = &call {
        properties.nonstrict |= !function.def.strict;
        properties.set_returning |= function.def.returns_set();
        return Ok(function.def.volatility);
    }
    let volatility = match super::super::operators::concatenation_volatility_with_control(
        context, binding, arguments, parameters, schema, control,
    )? {
        Some(volatility) => volatility,
        None => crate::semantics::volatility::function_volatility_with_binding_and_control(
            context.volatility,
            name,
            binding,
            arity,
            control,
        )?,
    };
    if let Call::Builtin(routine) = call {
        properties.nonstrict |= !routine.strict;
        properties.set_returning |= routine.returns_set();
        return Ok(volatility);
    }
    properties.nonstrict |= strictness(name, binding, arity, control)? != Some(true);
    let dispatch = crate::semantics::builtin_function_dispatch_name_with_control(name, control)?;
    properties.set_returning |= crate::semantics::sets::validation::builtin_returns_set(&dispatch);
    Ok(volatility)
}

fn strictness(
    name: &str,
    binding: Option<&FunctionBinding>,
    arity: usize,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>, SQLError> {
    if let Some(binding) = binding {
        if binding.dispatch.is_some() {
            return Ok(crate::expr::bound_scalar_function_strictness(
                name,
                Some(binding),
                arity,
            ));
        }
        if !binding.builtin {
            return Ok(None);
        }
    }
    let name = crate::semantics::builtin_function_dispatch_name_with_control(
        binding.map_or(name, |binding| &binding.name),
        control,
    )?;
    Ok(crate::expr::builtin_scalar_function_strictness(
        &name, arity,
    ))
}
