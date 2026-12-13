//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static column and routine lookup used by query analysis.

use super::super::{ColumnType, SQLError, SQLParam, ScalarExpr};
use crate::ast::FunctionBinding;
use crate::routines::RoutineResolution;
use crate::schema::ScalarTypeSchema;
use crate::type_resolution::builtin_function_type_with_resolver;
use crate::{FunctionTypeResolver, RowSchema, ScalarOrder};
use std::collections::BTreeSet;

pub(super) fn validate_unqualified_column(
    schema: &RowSchema,
    fallback: Option<&RowSchema>,
    column: &str,
) -> Result<(), SQLError> {
    if column == crate::semantics::SCORE_COLUMN {
        if schema.score_source_is_ambiguous(None) {
            return Err(SQLError::AmbiguousColumn(column.to_string()));
        }
        if schema.score_source_column(None).is_some() {
            return Ok(());
        }
    }
    if schema.column_is_ambiguous(column) {
        return Err(SQLError::AmbiguousColumn(column.to_string()));
    }
    schema.require_lateral_column(column)?;
    if matches!(
        column,
        crate::semantics::DOC_ID_COLUMN | crate::semantics::SCORE_COLUMN
    ) && !schema.has_unqualified_column(column)
        && pseudo_column_qualifiers(schema, column).len() > 1
    {
        return Err(SQLError::AmbiguousColumn(column.to_string()));
    }
    if schema.has_unqualified_column(column) {
        return Ok(());
    }
    if schema.has_qualifier(column) {
        return Ok(());
    }
    if schema.columns_are_open(None) {
        return Ok(());
    }
    if let Some(fallback) = fallback {
        if fallback.column_is_ambiguous(column) {
            return Err(SQLError::AmbiguousColumn(column.to_string()));
        }
        fallback.require_lateral_column(column)?;
        if fallback.has_unqualified_column(column) {
            return Ok(());
        }
        if fallback.has_qualifier(column) {
            return Ok(());
        }
        if fallback.columns_are_open(None) {
            return Ok(());
        }
    }
    for candidate in std::iter::once(schema).chain(fallback) {
        if let Some(error) = candidate.unavailable_column_error(column) {
            return Err(error);
        }
        if let Some(error) = candidate.qualified_only_column_error(column) {
            return Err(error);
        }
    }
    if let Some(hint) = std::iter::once(schema)
        .chain(fallback)
        .find_map(|candidate| candidate.unqualified_column_hint(column))
    {
        return Err(SQLError::Diagnostic {
            sqlstate: "42703".into(),
            message: SQLError::UnknownColumn(column.into()).to_string(),
            detail: None,
            hint: Some(hint),
        });
    }
    Err(SQLError::UnknownColumn(column.to_string()))
}

pub(super) fn validate_qualified_column(
    schema: &RowSchema,
    fallback: Option<&RowSchema>,
    qualifier: &str,
    column: &str,
) -> Result<(), SQLError> {
    for candidate in std::iter::once(schema).chain(fallback) {
        if !candidate.has_qualifier(qualifier) {
            continue;
        }
        candidate.require_lateral_qualifier(qualifier)?;
        if candidate.qualified_column_is_ambiguous(qualifier, column) {
            return Err(SQLError::AmbiguousColumn(format!("{qualifier}.{column}")));
        }
        if candidate.has_qualified_column(qualifier, column)
            || candidate.columns_are_open(Some(qualifier))
        {
            return Ok(());
        }
        return Err(candidate.missing_qualified_column(qualifier, column));
    }
    for candidate in std::iter::once(schema).chain(fallback) {
        if let Some(error) = candidate.unavailable_qualifier_error(qualifier) {
            return Err(error);
        }
    }
    Err(SQLError::Routine {
        sqlstate: "42P01".into(),
        message: format!("missing FROM-clause entry for table \"{qualifier}\""),
    })
}

fn pseudo_column_qualifiers(schema: &RowSchema, column: &str) -> BTreeSet<String> {
    schema_qualifiers(schema)
        .into_iter()
        .filter(|qualifier| schema.has_qualified_column(qualifier, column))
        .collect()
}

fn schema_qualifiers(schema: &RowSchema) -> BTreeSet<String> {
    schema
        .identities()
        .iter()
        .filter_map(|identity| identity.qualifier())
        .chain(
            schema
                .typed_virtual_identities()
                .filter_map(|(identity, _)| identity.qualifier()),
        )
        .map(str::to_string)
        .collect()
}

pub(super) struct ScalarFunctionValidation<'a> {
    pub(super) name: &'a str,
    pub(super) binding: Option<&'a FunctionBinding>,
    pub(super) args: &'a [ScalarExpr],
    pub(super) order_by: &'a [ScalarOrder],
    pub(super) expression: &'a ScalarExpr,
    pub(super) schema: &'a dyn ScalarTypeSchema,
    pub(super) params: &'a [SQLParam],
    pub(super) resolver: &'a dyn FunctionTypeResolver,
}

pub(super) fn validate_scalar_function(
    routines: &dyn RoutineResolution,
    validation: ScalarFunctionValidation<'_>,
) -> Result<(), SQLError> {
    let ScalarFunctionValidation {
        name,
        binding,
        args,
        order_by,
        expression,
        schema,
        params,
        resolver,
    } = validation;
    let identity = name.to_ascii_lowercase();
    let lower = crate::semantics::builtin_function_dispatch_name(&identity);
    if binding.and_then(|binding| binding.dispatch).is_some() {
        crate::scalar_type_with_resolver(expression, schema, params, resolver)?;
        return Ok(());
    }
    crate::scalar_call_arguments(args)?;
    if routines.has_registered_scalar_function(&identity)
        || (binding.is_none_or(|binding| binding.builtin)
            && routines.has_registered_table_function(&identity))
    {
        return Ok(());
    }
    if validate_fixed_builtin(name, binding, args, schema, params, resolver)? {
        return Ok(());
    }
    if let Some(valid) =
        sequence_function_signature_matches(&lower, args, schema, params, resolver)?
    {
        if valid {
            return Ok(());
        }
        if resolve_sql_function(routines, name, binding, args, schema, params, resolver)?.is_some()
        {
            return Ok(());
        }
        return Err(undefined_function(name, args, schema, params, resolver));
    }
    if matches!(
        lower.as_ref(),
        "uuid_extract_version" | "uuid_extract_timestamp"
    ) {
        return validate_uuid_extraction_function(name, args, schema, params, resolver);
    }
    if binding.is_none() && matches!(lower.as_ref(), "array_sort" | "array_reverse") {
        crate::scalar_type_with_resolver(expression, schema, params, resolver)?;
        return Ok(());
    }
    if crate::registry::is_registered(&lower)
        || crate::semantics::is_builtin_aggregate(expression)
        || routines.has_registered_aggregate_function(&identity)
        || builtin_scalar_function(&lower, args.len())
    {
        return Ok(());
    }
    if resolve_sql_function(routines, name, binding, args, schema, params, resolver)?.is_some() {
        return Ok(());
    }
    if builtin_function_type_with_resolver(name, args, order_by, schema, params, resolver)?
        .is_some()
    {
        return Ok(());
    }
    Err(undefined_function(name, args, schema, params, resolver))
}

pub(super) fn validate_ordered_function(
    routines: &dyn RoutineResolution,
    validation: ScalarFunctionValidation<'_>,
    within_group: bool,
    distinct: bool,
    filtered: bool,
) -> Result<(), SQLError> {
    let ScalarFunctionValidation {
        name,
        binding,
        args,
        order_by,
        schema,
        params,
        resolver,
        ..
    } = &validation;
    let (mut names, mut types, variadic) =
        crate::function_call_argument_signature(args, *schema, params, Some(*resolver))?;
    if within_group {
        for order in *order_by {
            names.push(None);
            types.push(
                crate::common_context_expression_type(
                    &order.expr,
                    *schema,
                    params,
                    Some(*resolver),
                )?
                .and_then(|ty| {
                    crate::effective_overload_argument_type_with_params(
                        &order.expr,
                        Some(ty),
                        params,
                    )
                }),
            );
        }
    }
    let selected =
        super::super::ordered_calls::resolve(name, *binding, &names, &types, variadic, *resolver)?;
    let kind = if let Some((_, kind)) = selected {
        kind
    } else if crate::resolve_fixed_builtin_call(
        name,
        *binding,
        &names,
        &types,
        variadic,
        Some(*resolver),
    )?
    .is_some()
        || resolver
            .resolve_function_overload(name, *binding, &names, &types, variadic)?
            .is_some()
    {
        super::super::ordered_calls::Kind::Ordinary
    } else {
        let lower = crate::semantics::builtin_function_dispatch_name(name);
        if routines.has_registered_aggregate_function(name) {
            super::super::ordered_calls::Kind::Aggregate
        } else if routines.has_registered_scalar_function(name)
            || crate::registry::is_registered(&lower)
            || builtin_scalar_function(&lower, types.len())
        {
            super::super::ordered_calls::Kind::Ordinary
        } else {
            return Err(crate::type_resolution::function_resolution_error(
                "42883",
                name,
                &names,
                &types,
                "does not exist",
            ));
        }
    };
    super::super::ordered_calls::validate(
        name,
        kind,
        super::super::ordered_calls::Modifiers {
            direct: super::super::ordered_calls::DirectArguments::from(*args),
            ordered: order_by.len(),
            within_group,
            distinct,
            filtered,
        },
        &names,
        &types,
    )
}

fn validate_fixed_builtin(
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<bool, SQLError> {
    if !crate::is_fixed_builtin(name) {
        return Ok(false);
    }
    let (argument_names, argument_types, explicit_variadic) =
        crate::function_call_argument_signature(args, schema, params, Some(resolver))?;
    crate::resolve_fixed_builtin_call(
        name,
        binding,
        &argument_names,
        &argument_types,
        explicit_variadic,
        Some(resolver),
    )
    .map(|resolved| resolved.is_some())
}

fn sequence_function_signature_matches(
    name: &str,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<Option<bool>, SQLError> {
    let Some(operation) = crate::catalog::builtin_routines::SequenceFunction::lookup(name) else {
        return Ok(None);
    };
    let Some(signature) = operation.signature(args.len()) else {
        return Ok(Some(false));
    };
    let (argument_names, argument_types, explicit_variadic) =
        crate::function_call_argument_signature(args, schema, params, Some(resolver))?;
    if explicit_variadic {
        return Ok(Some(false));
    }
    let parameters = signature
        .argument_types
        .iter()
        .map(|&oid| crate::FunctionParameterDescriptor {
            name: None,
            type_name: crate::catalog::type_metadata::catalog_type_name(oid).into(),
            has_default: false,
        })
        .collect::<Vec<_>>();
    Ok(Some(
        crate::match_function_signature(&parameters, &argument_names, &argument_types).is_some(),
    ))
}

fn validate_uuid_extraction_function(
    name: &str,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<(), SQLError> {
    let call_arguments = crate::scalar_call_arguments(args)?;
    let valid = if let [argument] = call_arguments.as_slice() {
        argument.name.is_none()
            && !argument.explicit_variadic
            && crate::common_context_expression_type(
                argument.value,
                schema,
                params,
                Some(resolver),
            )?
            .as_ref()
            .is_none_or(uuid_compatible_type)
    } else {
        false
    };
    if valid {
        Ok(())
    } else {
        Err(undefined_function(name, args, schema, params, resolver))
    }
}

fn uuid_compatible_type(ty: &ColumnType) -> bool {
    match ty {
        ColumnType::Uuid => true,
        ColumnType::Domain { base, .. } => uuid_compatible_type(base),
        _ => false,
    }
}

/// What `func_get_detail` found for a window call's name and arguments.
enum WindowCallKind {
    WindowFunction,
    /// An ordered-set or hypothetical-set aggregate.
    OrderedSetAggregate,
    Aggregate,
    Ordinary,
}

/// Validate a window call as `ParseFuncOrColumn` does: resolve the function by its arguments, which include a `WITHIN GROUP` call's ordering expressions, then reject what that kind of function cannot take. `call` holds the arguments, whether the call has `FILTER`, and its other aggregate modifiers.
pub(in crate::binding) fn validate_window_function(
    routines: &dyn RoutineResolution,
    name: &str,
    (args, filtered, modifiers): (&[ScalarExpr], bool, crate::ast::WindowCallModifiers),
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<(), SQLError> {
    let kind = window_call_kind(routines, name, args, schema, params, resolver)?
        .ok_or_else(|| undefined_function(name, args, schema, params, resolver))?;
    let wrong_object = |message: String| SQLError::Routine {
        sqlstate: "42809".into(),
        message,
    };
    let unsupported = |message: &str| SQLError::Routine {
        sqlstate: "0A000".into(),
        message: message.into(),
    };
    match kind {
        WindowCallKind::Ordinary => {
            let modifier = if modifiers.distinct {
                "DISTINCT"
            } else if modifiers.within_group {
                "WITHIN GROUP"
            } else if modifiers.ordered {
                "ORDER BY"
            } else if filtered {
                "FILTER"
            } else {
                return Err(wrong_object(format!(
                    "OVER specified, but {name} is not a window function nor an aggregate function"
                )));
            };
            Err(wrong_object(format!(
                "{modifier} specified, but {name} is not an aggregate function"
            )))
        }
        WindowCallKind::OrderedSetAggregate => Err(if modifiers.within_group {
            unsupported(&format!(
                "OVER is not supported for ordered-set aggregate {name}"
            ))
        } else {
            wrong_object(format!(
                "WITHIN GROUP is required for ordered-set aggregate {name}"
            ))
        }),
        WindowCallKind::Aggregate | WindowCallKind::WindowFunction => {
            let aggregate = matches!(kind, WindowCallKind::Aggregate);
            if modifiers.within_group {
                return Err(wrong_object(if aggregate {
                    format!(
                        "{name} is not an ordered-set aggregate, so it cannot have WITHIN GROUP"
                    )
                } else {
                    format!("window function {name} cannot have WITHIN GROUP")
                }));
            }
            if modifiers.distinct {
                return Err(unsupported(
                    "DISTINCT is not implemented for window functions",
                ));
            }
            if aggregate && args.is_empty() {
                return Err(wrong_object(format!(
                    "{name}(*) must be used to call a parameterless aggregate function"
                )));
            }
            if modifiers.ordered {
                return Err(unsupported(
                    "aggregate ORDER BY is not implemented for window functions",
                ));
            }
            if !aggregate && filtered {
                return Err(unsupported(
                    "FILTER is not implemented for non-aggregate window functions",
                ));
            }
            Ok(())
        }
    }
}

/// `func_get_detail` for a window call: the built-in window functions, the ordered-set aggregates with their direct and ordered arguments, the built-in and registered aggregates, and then any other function the arguments resolve; `None` when nothing matches.
fn window_call_kind(
    routines: &dyn RoutineResolution,
    name: &str,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<Option<WindowCallKind>, SQLError> {
    let lower = crate::semantics::builtin_function_dispatch_name(name);
    let native = crate::semantics::windows::BuiltinWindowFunction::from_dispatch_name(&lower);
    if native.is_some_and(|function| function.accepts(args.len())) {
        return Ok(Some(WindowCallKind::WindowFunction));
    }
    let kind = match (lower.as_ref(), args.len()) {
        ("percentile_cont" | "percentile_disc", 2)
        | ("mode", 1)
        | ("rank" | "dense_rank" | "percent_rank" | "cume_dist", 1..) => {
            Some(WindowCallKind::OrderedSetAggregate)
        }
        (
            "count" | "sum" | "avg" | "min" | "max" | "array_agg" | "json_agg" | "jsonb_agg"
            | "bool_and" | "bool_or" | "stddev" | "stddev_samp" | "stddev_pop" | "variance"
            | "var_samp" | "var_pop",
            1,
        )
        | ("count", 0)
        | ("string_agg" | "json_object_agg" | "jsonb_object_agg", 2) => {
            Some(WindowCallKind::Aggregate)
        }
        _ if routines.has_registered_aggregate_function(name) => Some(WindowCallKind::Aggregate),
        _ => None,
    };
    if kind.is_some() {
        return Ok(kind);
    }
    // The built-in window and ordered-set functions have no other signatures; only a user routine can take these arguments.
    if native.is_some()
        || matches!(
            lower.as_ref(),
            "percentile_cont" | "percentile_disc" | "mode"
        )
    {
        return Ok(
            resolve_sql_function(routines, name, None, args, schema, params, resolver)?
                .map(|_| WindowCallKind::Ordinary),
        );
    }
    let call = ScalarExpr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: name.to_string(),
        binding: None,
        args: args.to_vec(),
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    // A built-in aggregate reaching here has no overload for these arguments.
    Ok((!crate::semantics::is_builtin_aggregate(&call)
        && validate_scalar_function(
            routines,
            ScalarFunctionValidation {
                name,
                binding: None,
                args,
                order_by: &[],
                expression: &call,
                schema,
                params,
                resolver,
            },
        )
        .is_ok())
    .then_some(WindowCallKind::Ordinary))
}

pub(super) fn validate_table_function(
    context: crate::semantics::TableFunctionAnalysis<'_>,
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    input: &RowSchema,
    params: &[SQLParam],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<crate::semantics::SelectedTableFunction>, SQLError> {
    let selected = crate::semantics::resolve_table_function_with_control(
        crate::semantics::TableFunctionAnalysis { ..context },
        name,
        binding,
        args,
        input,
        params,
        control,
    )?;
    if matches!(
        selected,
        Some(crate::semantics::SelectedTableFunction::User(_))
    ) {
        return Ok(selected);
    }
    let identity = crate::semantics::lowercase_function_name_with_control(name, control)?;
    let lower = crate::semantics::builtin_function_dispatch_name_with_control(&identity, control)?;
    if binding.is_none_or(|binding| binding.builtin)
        && (crate::semantics::is_builtin_table_function(&lower)
            || crate::registry::is_operator_join_table_function(&lower)
            || context
                .routines
                .has_registered_table_function_with_control(&identity, control)?)
    {
        return Ok(selected);
    }
    Err(undefined_function(name, args, input, params, context.types))
}

fn resolve_sql_function(
    routines: &dyn RoutineResolution,
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<Option<crate::routines::SQLRoutine>, SQLError> {
    let (argument_names, argument_types, explicit_variadic) =
        crate::function_call_argument_signature(args, schema, params, Some(resolver))?;
    if binding.is_none() && routines.lookup_visible_sql_functions(name)?.is_none() {
        return Ok(None);
    }
    routines.resolve_static_sql_function(
        name,
        binding,
        &argument_names,
        &argument_types,
        explicit_variadic,
    )
}

fn named_argument(expression: &ScalarExpr) -> (Option<String>, &ScalarExpr) {
    crate::scalar_call_argument(expression).map_or((None, expression), |argument| {
        (argument.name.map(str::to_string), argument.value)
    })
}

fn builtin_scalar_function(name: &str, argument_count: usize) -> bool {
    if crate::expr::variadic_any::minimum_arguments(name)
        .is_some_and(|minimum| argument_count < minimum)
    {
        return false;
    }
    if crate::expr::builtin_scalar_function_strictness(name, argument_count).is_some() {
        return true;
    }
    matches!(
        (name, argument_count),
        (
            "pi" | "random" | "now" | "current_timestamp" | "current_date",
            0
        ) | (
            "clock_timestamp"
                | "statement_timestamp"
                | "transaction_timestamp"
                | "current_time"
                | "localtime"
                | "localtimestamp"
                | "timeofday"
                | "current_database"
                | "current_catalog"
                | "current_schema"
                | "current_user"
                | "session_user"
                | "gen_random_uuid"
                | "uuidv4"
                | "merge_action",
            0
        ) | ("uuidv7", 0..=1)
            | ("setseed", 1)
            | ("crc32" | "crc32c", 1)
            | ("get_byte", 2)
            | ("div", 2)
            | ("generate_series", 2..=3)
            | ("unnest", 1..)
            | ("array_sample", 2)
    )
}

pub(super) fn undefined_function(
    name: &str,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> SQLError {
    let args = if matches!(args, [ScalarExpr::Star]) {
        &[]
    } else {
        args
    };
    let signature = args
        .iter()
        .map(|argument| {
            let (argument_name, value) = named_argument(argument);
            let ty = crate::common_context_expression_type(value, schema, params, Some(resolver))
                .ok()
                .and_then(|ty| {
                    crate::effective_overload_argument_type_with_params(value, ty, params)
                })
                .map_or_else(|| "unknown".to_string(), |ty| ty.regtype_name());
            argument_name.map_or(ty.clone(), |name| format!("{name} => {ty}"))
        })
        .collect::<Vec<_>>()
        .join(", ");
    SQLError::undefined_function_call(&crate::type_resolution::diagnostic_signature(
        name, &signature,
    ))
}
