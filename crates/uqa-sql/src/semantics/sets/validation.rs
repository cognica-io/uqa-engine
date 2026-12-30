//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Set-returning expression detection and SQL context validation.

mod production;
pub(crate) use production::expression_may_return_set_with_work;
pub use production::{
    expression_may_return_set_with_control, expressions_may_return_set_with_control,
    function_may_return_set_with_control, SetFunctionAnalysis,
};

use crate::ast::FunctionBinding;
use crate::plan::{ProjectionPlan, QueryBlockPlan, SourcePlan};
use crate::{FunctionTypeResolver, RowSchema, ScalarExpr, ScalarFrameBound};
use crate::{SQLError, SQLParam};

use super::placement::{
    conditional_set_error, row_comparison_set_error, set_argument_error, top_level_from,
    SetPlacement,
};
use super::placement_scope::placing_set_calls;
use super::{PhysicalProjection, SetFunctionCatalog};
use crate::binding::context::BindingContext;
use crate::semantics::aggregates::is_aggregate;

const SET_RETURNING_BUILTINS: &[&str] = &[
    "aclexplode",
    crate::catalog::builtin_routines::SeriesFunction::NAME,
    "pg_listening_channels",
    "regexp_matches",
    "regexp_split_to_table",
    "string_to_table",
    "unnest",
];

pub fn builtin_returns_set(name: &str) -> bool {
    crate::catalog::builtin_routines::JSONFunction::table(name, None).is_some()
        || crate::catalog::record_function::CatalogRecord::lookup(name)
            .is_some_and(crate::catalog::record_function::CatalogRecord::returns_set)
        || SET_RETURNING_BUILTINS.binary_search(&name).is_ok()
}

pub(super) fn bound_builtin_returns_set(name: &str) -> bool {
    let local = match name.split_once('.') {
        Some((schema, local)) if schema.eq_ignore_ascii_case("pg_catalog") => local,
        _ => name,
    };
    crate::catalog::builtin_routines::JSONFunction::table(name, None).is_some()
        || crate::catalog::record_function::CatalogRecord::lookup(name)
            .is_some_and(crate::catalog::record_function::CatalogRecord::returns_set)
        || SET_RETURNING_BUILTINS
            .binary_search_by(|candidate| {
                candidate
                    .bytes()
                    .cmp(local.bytes().map(|byte| byte.to_ascii_lowercase()))
            })
            .is_ok()
}

pub fn function_may_return_set(
    engine: &dyn crate::routines::RoutineResolution,
    resolver: &dyn FunctionTypeResolver,
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<bool, SQLError> {
    function_may_return_set_with_control(
        SetFunctionAnalysis {
            routines: engine,
            types: resolver,
        },
        name,
        binding,
        args,
        schema,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

pub fn resolve_set_function_binding(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<Option<FunctionBinding>, SQLError> {
    Ok(resolve_set_function_binding_with_control(
        SetFunctionAnalysis {
            routines: engine,
            types: resolver,
        },
        name,
        binding,
        args,
        schema,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .map(|selected| {
        selected
            .into_uncontrolled()
            .expect("ordinary set-function binding")
    }))
}

pub(super) fn resolve_set_function_binding_with_control(
    context: SetFunctionAnalysis<'_>,
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    schema: &RowSchema,
    params: &[SQLParam],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<FunctionBinding>>, SQLError> {
    let signature = crate::function_call_argument_signature_with_control(
        args,
        schema,
        params,
        Some(context.types),
        control,
    )?;
    let unbound_without_routines = binding.is_none()
        && !context
            .routines
            .visible_function_setness_with_control(name, control)?
            .found;
    if let Some(resolved) = crate::type_resolution::resolve_fixed_builtin_call_with_control(
        name,
        binding,
        &signature.0,
        &signature.1,
        signature.2,
        Some(context.types),
        control,
    )? {
        // A call keeps its recorded built-in binding. A stored call analyzed before its built-in had catalog signatures takes the selected declaration, which EXECUTE authorization identifies.
        return (binding.is_none() || !resolved.selected.binding.builtin)
            .then(|| {
                crate::plan::copy::copy_syntax_with_control(&resolved.selected.binding, control)
            })
            .transpose();
    }
    if unbound_without_routines {
        return Ok(None);
    }
    match context
        .routines
        .resolve_static_sql_function_binding_with_control(
            name,
            binding,
            &signature.0,
            &signature.1,
            signature.2,
            control,
        )? {
        Some(selected) => Ok(Some(selected)),
        None => binding
            .map(|binding| crate::plan::copy::copy_syntax_with_control(binding, control))
            .transpose(),
    }
}

pub fn projections_may_return_set(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    projections: &[PhysicalProjection],
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<bool, SQLError> {
    for (_, expression) in projections {
        if expression_may_return_set(engine, resolver, expression, schema, params)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn expression_may_return_set(
    engine: &dyn crate::routines::RoutineResolution,
    resolver: &dyn FunctionTypeResolver,
    expression: &ScalarExpr,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<bool, SQLError> {
    expression_may_return_set_with_control(
        engine,
        resolver,
        expression,
        schema,
        params,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )
}

fn expressions_may_return_set<'a>(
    engine: &dyn crate::routines::RoutineResolution,
    resolver: &dyn FunctionTypeResolver,
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<bool, SQLError> {
    for expression in expressions {
        if expression_may_return_set(engine, resolver, expression, schema, params)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn frame_bound_expression(bound: &ScalarFrameBound) -> Option<&ScalarExpr> {
    match bound {
        ScalarFrameBound::Preceding(expression) | ScalarFrameBound::Following(expression) => {
            Some(expression)
        }
        ScalarFrameBound::UnboundedPreceding
        | ScalarFrameBound::UnboundedFollowing
        | ScalarFrameBound::CurrentRow => None,
    }
}

/// Reject `expressions` when any contains a set-returning call outside its subqueries.
fn reject_set_descendant<'a>(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    schema: &RowSchema,
    params: &[SQLParam],
    error: impl FnOnce() -> SQLError,
) -> Result<(), SQLError> {
    if expressions_may_return_set(engine, resolver, expressions, schema, params)? {
        return Err(error());
    }
    Ok(())
}

/// Reject a set-returning call in a clause whose expression kind admits none.
fn reject_set_placement<'a>(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    schema: &RowSchema,
    params: &[SQLParam],
    placement: SetPlacement,
) -> Result<(), SQLError> {
    if expressions_may_return_set(engine, resolver, expressions, schema, params)? {
        placement.admit(true)?;
    }
    Ok(())
}

/// Check a target-list expression in `PostgreSQL`'s transformation order: each construct's inputs first, then the construct.
#[expect(
    clippy::too_many_lines,
    reason = "one ordered dispatch covers every scalar expression"
)]
fn validate_set_context(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    expression: &ScalarExpr,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    let validate = |expression| validate_set_context(engine, resolver, expression, schema, params);
    let returns_set =
        |expression| expression_may_return_set(engine, resolver, expression, schema, params);
    match expression {
        ScalarExpr::Func {
            name,
            args,
            binding,
            order_by,
            filter,
            ..
        } => {
            for argument in args {
                validate(argument)?;
            }
            if let Some(filter) = filter {
                reject_set_placement(
                    engine,
                    resolver,
                    [filter.as_ref()],
                    schema,
                    params,
                    SetPlacement::Filter,
                )?;
            }
            for order in order_by {
                validate(&order.expr)?;
            }
            if is_aggregate(engine, expression) {
                reject_set_descendant(
                    engine,
                    resolver,
                    args.iter().chain(order_by.iter().map(|order| &order.expr)),
                    schema,
                    params,
                    || {
                        conditional_set_error(
                            "aggregate function calls cannot contain set-returning function calls",
                        )
                    },
                )?;
            } else if let Some(message) =
                super::placement::conditional_set_restriction(name, binding.as_ref())
            {
                reject_set_descendant(engine, resolver, args, schema, params, || {
                    conditional_set_error(message)
                })?;
            }
        }
        ScalarExpr::WindowCall {
            args, spec, filter, ..
        } => {
            for argument in args {
                validate(argument)?;
            }
            if let Some(filter) = filter {
                reject_set_placement(
                    engine,
                    resolver,
                    [filter.as_ref()],
                    schema,
                    params,
                    SetPlacement::Filter,
                )?;
            }
            reject_set_descendant(engine, resolver, args, schema, params, || {
                conditional_set_error(
                    "window function calls cannot contain set-returning function calls",
                )
            })?;
            for expression in spec
                .partition_by
                .iter()
                .chain(spec.order_by.iter().map(|order| &order.expr))
            {
                validate(expression)?;
            }
            if let Some(frame) = &spec.frame {
                reject_set_placement(
                    engine,
                    resolver,
                    [&frame.start, &frame.end]
                        .into_iter()
                        .filter_map(frame_bound_expression),
                    schema,
                    params,
                    SetPlacement::WindowFrame(frame.mode),
                )?;
            }
        }
        ScalarExpr::Case {
            base,
            when,
            else_branch,
        } => {
            if let Some(base) = base {
                validate(base)?;
            }
            for (condition, result) in when {
                validate(condition)?;
                // A searched WHEN is coerced to boolean; a simple CASE compares a placeholder for its base with the WHEN value.
                if returns_set(condition)? {
                    return Err(set_argument_error("CASE/WHEN"));
                }
                validate(result)?;
            }
            if let Some(branch) = else_branch {
                validate(branch)?;
            }
            let descendants = base
                .iter()
                .map(AsRef::as_ref)
                .chain(
                    when.iter()
                        .flat_map(|(condition, result)| [condition, result]),
                )
                .chain(else_branch.iter().map(AsRef::as_ref));
            reject_set_descendant(engine, resolver, descendants, schema, params, || {
                conditional_set_error("set-returning functions are not allowed in CASE")
            })?;
        }
        ScalarExpr::Not(inner) => {
            validate(inner)?;
            if returns_set(inner)? {
                return Err(set_argument_error("NOT"));
            }
        }
        ScalarExpr::UnaryMinus(inner)
        | ScalarExpr::IsNull { expr: inner, .. }
        | ScalarExpr::Cast { expr: inner, .. }
        | ScalarExpr::Collated { expr: inner, .. } => validate(inner)?,
        ScalarExpr::And(items) | ScalarExpr::Or(items) => {
            let construct = if matches!(expression, ScalarExpr::And(_)) {
                "AND"
            } else {
                "OR"
            };
            for item in items {
                validate(item)?;
                if returns_set(item)? {
                    return Err(set_argument_error(construct));
                }
            }
        }
        ScalarExpr::InList { expr, list, .. } => {
            validate(expr)?;
            for item in list {
                validate(item)?;
            }
            reject_set_descendant(engine, resolver, list, schema, params, || {
                set_argument_error("IN")
            })?;
        }
        ScalarExpr::Between { expr, low, high } => {
            for item in [expr, low, high] {
                validate(item)?;
            }
            reject_set_descendant(
                engine,
                resolver,
                [expr.as_ref(), low.as_ref(), high.as_ref()],
                schema,
                params,
                || set_argument_error("AND"),
            )?;
        }
        ScalarExpr::Array(items)
        | ScalarExpr::Row(items)
        | ScalarExpr::CompositeRow { items, .. } => {
            for item in items {
                validate(item)?;
            }
        }
        ScalarExpr::Binary { lhs, rhs, .. } => {
            validate(lhs)?;
            validate(rhs)?;
            if matches!(
                (lhs.as_ref(), rhs.as_ref()),
                (ScalarExpr::Row(_), ScalarExpr::Row(_))
            ) {
                reject_set_descendant(
                    engine,
                    resolver,
                    [lhs.as_ref(), rhs.as_ref()],
                    schema,
                    params,
                    row_comparison_set_error,
                )?;
            }
        }
        ScalarExpr::InSubquery { expr, .. } | ScalarExpr::QuantifiedSubquery { expr, .. } => {
            validate(expr)?;
            reject_set_descendant(
                engine,
                resolver,
                [expr.as_ref()],
                schema,
                params,
                row_comparison_set_error,
            )?;
        }
        ScalarExpr::Default
        | ScalarExpr::Star
        | ScalarExpr::QualifiedStar(_)
        | ScalarExpr::Column(_)
        | ScalarExpr::Position(_)
        | ScalarExpr::InternalColumn(_)
        | ScalarExpr::QualifiedColumn { .. }
        | ScalarExpr::Literal(_)
        | ScalarExpr::TypedLiteral { .. }
        | ScalarExpr::RetainedLiteral(_)
        | ScalarExpr::Param(_)
        | ScalarExpr::ScalarSubquery(_)
        | ScalarExpr::ArraySubquery(_)
        | ScalarExpr::Exists { .. } => {}
    }
    Ok(())
}

pub fn validate_projection_set_contexts(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    projections: &[ProjectionPlan],
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    if !placing_set_calls() {
        return Ok(());
    }
    for projection in projections {
        validate_set_context(engine, resolver, &projection.expr, schema, params)?;
    }
    Ok(())
}

/// Check a query block's clauses in `PostgreSQL`'s transformation order: the target list, WHERE, HAVING, ORDER BY, GROUP BY, DISTINCT ON, OFFSET, LIMIT and FROM, then the row-locking clause. A block of a stored definition is not checked again.
pub fn validate_query_set_contexts(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    statement: &QueryBlockPlan,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    if !placing_set_calls() {
        return Ok(());
    }
    validate_projection_set_contexts(engine, resolver, &statement.projections, schema, params)?;
    for (clause, placement) in [
        (statement.r#where.as_ref(), SetPlacement::Where),
        (statement.having.as_ref(), SetPlacement::Having),
    ] {
        reject_set_placement(engine, resolver, clause, schema, params, placement)?;
    }
    for expression in statement
        .order_by
        .iter()
        .map(|order| &order.expr)
        .chain(statement.group_by.iter())
        .chain(statement.grouping_sets.iter().flatten())
        .chain(statement.distinct_on.iter())
    {
        validate_set_context(engine, resolver, expression, schema, params)?;
    }
    for (clause, placement) in [
        (statement.offset.as_ref(), SetPlacement::Offset),
        (statement.limit.as_ref(), SetPlacement::Limit),
    ] {
        reject_set_placement(engine, resolver, clause, schema, params, placement)?;
    }
    if let Some(source) = statement.from.as_ref() {
        validate_source_set_contexts(engine, resolver, source, schema, params)?;
    }
    if let Some(locking) = statement.locking.first() {
        for projection in &statement.projections {
            if expression_may_return_set(engine, resolver, &projection.expr, schema, params)? {
                return Err(SQLError::Unsupported(format!(
                    "{} is not allowed with set-returning functions in the target list",
                    locking.strength.sql_name()
                )));
            }
        }
    }
    Ok(())
}

fn validate_source_set_contexts(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    source: &SourcePlan,
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    match source {
        crate::plan::SourcePlan::RetainedRows(_) => {}
        SourcePlan::Join {
            left, right, on, ..
        } => {
            validate_source_set_contexts(engine, resolver, left, schema, params)?;
            validate_source_set_contexts(engine, resolver, right, schema, params)?;
            if let Some(condition) = on {
                reject_set_placement(
                    engine,
                    resolver,
                    [condition],
                    schema,
                    params,
                    SetPlacement::JoinCondition,
                )?;
            }
        }
        SourcePlan::Values { rows, .. } => {
            validate_values_set_contexts(engine, resolver, rows, schema, params)?;
        }
        SourcePlan::Function { args, .. } => {
            reject_set_descendant(engine, resolver, args, schema, params, top_level_from)?;
        }
        SourcePlan::FunctionGroup { functions, .. } => {
            for function in functions {
                reject_set_descendant(
                    engine,
                    resolver,
                    &function.args,
                    schema,
                    params,
                    top_level_from,
                )?;
            }
        }
        SourcePlan::Subquery { .. } | SourcePlan::Table { .. } => {}
    }
    Ok(())
}

pub fn validate_source_set_contexts_before_build(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    source: &SourcePlan,
    params: &[SQLParam],
    ctes: &BindingContext<'_>,
    outer: Option<&RowSchema>,
) -> Result<(), SQLError> {
    if !placing_set_calls() {
        return Ok(());
    }
    validate_source_set_contexts_in_scope(
        engine,
        resolver,
        source,
        params,
        ctes,
        crate::binding::SourceScope::new(outer),
    )
}

fn validate_source_set_contexts_in_scope(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    source: &SourcePlan,
    params: &[SQLParam],
    ctes: &BindingContext<'_>,
    scope: crate::binding::SourceScope<'_>,
) -> Result<(), SQLError> {
    let input = (!matches!(source, SourcePlan::Join { .. }))
        .then(|| scope.input(source))
        .flatten();
    let outer = input.as_ref();
    match source {
        crate::plan::SourcePlan::RetainedRows(_) => Ok(()),
        SourcePlan::Join {
            left,
            right,
            lateral,
            kind,
            ..
        } => {
            validate_source_set_contexts_in_scope(
                engine,
                resolver,
                left,
                params,
                ctes,
                scope.with_names(),
            )?;
            let left_schema = crate::binding::bind_source_plan_schema_in_scope(
                engine,
                left,
                params,
                ctes,
                scope.with_names(),
            )?;
            let preceding = scope.right_namespace(left, &left_schema, *kind);
            validate_source_set_contexts_in_scope(
                engine,
                resolver,
                right,
                params,
                ctes,
                crate::binding::SourceScope {
                    outer: scope.outer,
                    preceding: Some(&preceding),
                    inherited_lateral: *lateral,
                    retain_names: true,
                },
            )
        }
        SourcePlan::Values { rows, .. } => {
            let empty = RowSchema::default();
            validate_values_set_contexts(engine, resolver, rows, outer.unwrap_or(&empty), params)
        }
        SourcePlan::Function { args, .. } => {
            let empty = RowSchema::default();
            reject_set_descendant(
                engine,
                resolver,
                args,
                outer.unwrap_or(&empty),
                params,
                top_level_from,
            )
        }
        SourcePlan::FunctionGroup { functions, .. } => {
            let empty = RowSchema::default();
            for function in functions {
                reject_set_descendant(
                    engine,
                    resolver,
                    &function.args,
                    outer.unwrap_or(&empty),
                    params,
                    top_level_from,
                )?;
            }
            Ok(())
        }
        SourcePlan::Subquery { .. } | SourcePlan::Table { .. } => Ok(()),
    }
}

pub fn validate_values_set_contexts(
    engine: &dyn SetFunctionCatalog,
    resolver: &dyn FunctionTypeResolver,
    rows: &[Vec<ScalarExpr>],
    schema: &RowSchema,
    params: &[SQLParam],
) -> Result<(), SQLError> {
    if !placing_set_calls() {
        return Ok(());
    }
    reject_set_placement(
        engine,
        resolver,
        rows.iter().flatten(),
        schema,
        params,
        SetPlacement::Values,
    )
}

#[cfg(test)]
mod tests;
