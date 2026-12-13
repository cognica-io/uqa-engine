//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Aggregate expression replacement, input extraction, and observation.

use super::{
    eval_scalar, AggregateAccumulator, AggregateAccumulatorTemplate, AggregateOperation, SQLError,
    ScalarEvalContext, ScalarExpr, ScalarOrder, Value,
};

pub fn aggregate_input_value(
    name: &str,
    args: &[ScalarExpr],
    order_by: &[ScalarOrder],
    ctx: &ScalarEvalContext<'_>,
) -> Result<Value, SQLError> {
    input_value(AggregateOperation::resolve(name, None), args, order_by, ctx)
}

fn input_value(
    operation: Option<AggregateOperation>,
    args: &[ScalarExpr],
    order_by: &[ScalarOrder],
    ctx: &ScalarEvalContext<'_>,
) -> Result<Value, SQLError> {
    if operation == Some(AggregateOperation::Count)
        && (args.is_empty() || matches!(args, [ScalarExpr::Star]))
    {
        return Ok(Value::Int(1));
    }
    // Ordered-set aggregates: the percentile / mode fraction is a
    // direct positional argument; the value to fold comes from
    // `WITHIN GROUP (ORDER BY ...)` which the compiler parks in
    // `order_by[0]`.
    if operation.is_some_and(AggregateOperation::is_ordered_set) {
        return order_by
            .first()
            .map(|ob| eval_scalar(&ob.expr, ctx))
            .transpose()
            .map(|v| v.unwrap_or(Value::Null));
    }
    if operation == Some(AggregateOperation::StringAggregate) {
        let [value, delimiter] = args else {
            return Err(SQLError::TypeMismatch(
                "string_agg requires 2 arguments".into(),
            ));
        };
        let value = eval_scalar(value, ctx)?;
        let delimiter = eval_scalar(delimiter, ctx)?;
        return Ok(if matches!(value, Value::Null) {
            Value::Null
        } else {
            Value::List(vec![value, delimiter])
        });
    }
    if let Some(kind) = operation.filter(|kind| kind.is_json_object()) {
        return match args {
            [key_expr, value_expr] => {
                let key = eval_scalar(key_expr, ctx)?;
                if matches!(key, Value::Null) {
                    return Err(json_object_aggregate_null_key(kind));
                }
                let value = eval_scalar(value_expr, ctx)?;
                Ok(Value::List(vec![key, value]))
            }
            _ => Err(SQLError::TypeMismatch(format!(
                "{} requires 2 arguments",
                kind.identifier()
            ))),
        };
    }
    if let Some(kind) = operation.filter(|kind| kind.is_json_array()) {
        return match args {
            [arg] => eval_scalar(arg, ctx),
            _ => Err(SQLError::TypeMismatch(format!(
                "{} requires 1 argument",
                kind.identifier()
            ))),
        };
    }
    let arg = args
        .first()
        .ok_or_else(|| SQLError::Internal("aggregate missing arg".into()))?;
    eval_scalar(arg, ctx)
}

pub fn aggregate_input_values(
    args: &[ScalarExpr],
    ctx: &ScalarEvalContext<'_>,
) -> Result<Vec<Value>, SQLError> {
    args.iter()
        .map(|arg| match arg {
            ScalarExpr::Star => Ok(Value::Int(1)),
            other => eval_scalar(other, ctx),
        })
        .collect()
}

pub fn new_aggregate_accumulators_with_budget(
    context: &dyn crate::functions::AggregateFunctionRegistry,
    aggregate_targets: &[ScalarExpr],
    input_schema: &crate::RowSchema,
    params: &[uqa_sql::SQLParam],
    budget_bytes: usize,
) -> Result<Vec<AggregateAccumulator>, SQLError> {
    instantiate_aggregate_accumulators(
        &aggregate_accumulator_templates(context, aggregate_targets, input_schema, params)?,
        budget_bytes,
    )
}

pub fn aggregate_accumulator_templates(
    context: &dyn crate::functions::AggregateFunctionRegistry,
    aggregate_targets: &[ScalarExpr],
    input_schema: &crate::RowSchema,
    params: &[uqa_sql::SQLParam],
) -> Result<Vec<AggregateAccumulatorTemplate>, SQLError> {
    let resources = context.aggregate_comparison_resources()?;
    let control = resources.control();
    let has_enums = context
        .enum_labels()
        .is_some_and(uqa_sql::expr::enums::EnumLabelCatalog::has_enum_types);
    aggregate_targets
        .iter()
        .map(|expression| match expression {
            ScalarExpr::Func {
                name,
                binding,
                args,
                distinct,
                order_by,
                ..
            } => {
                let resolve_key = |expr: &ScalarExpr| -> Result<_, SQLError> {
                    let ty = crate::scalar_type_with_resolver(expr, input_schema, params, context)?;
                    Ok(crate::relational::SortKeyType::bound(
                        ty,
                        expr,
                        input_schema,
                    ))
                };
                let mut ordering_types = order_by
                    .iter()
                    .map(|key| resolve_key(&key.expr))
                    .collect::<Result<Vec<_>, _>>()?;
                let registered = match binding {
                    Some(selected) if selected.builtin => None,
                    Some(selected) => context.registered_aggregate_function(&selected.name),
                    None => context.registered_aggregate_function(name),
                };
                if let Some(function) = registered {
                    let mut template = AggregateAccumulatorTemplate::registered(function);
                    if *distinct {
                        for arg in args {
                            ordering_types.push(resolve_key(arg)?);
                        }
                        template = template.with_distinct_arguments(args.len());
                    }
                    return Ok(template
                        .with_ordering(if has_enums { ordering_types.len() } else { 0 })
                        .with_ordering_types(ordering_types, &control));
                }
                let operation = AggregateOperation::resolve(name, binding.as_ref());
                let input = args
                    .first()
                    .map(resolve_key)
                    .transpose()?
                    .unwrap_or_default();
                let mut template = AggregateAccumulatorTemplate::builtin_with_control(
                    operation,
                    input.ty.as_ref(),
                    input.collation,
                    &control,
                );
                if *distinct {
                    if operation.is_some_and(AggregateOperation::is_json_object)
                        || operation == Some(AggregateOperation::StringAggregate)
                    {
                        ordering_types.push(input);
                        for arg in args.iter().skip(1) {
                            ordering_types.push(resolve_key(arg)?);
                        }
                        template = template.with_distinct_arguments(args.len());
                    } else {
                        ordering_types.push(
                            if operation.is_some_and(AggregateOperation::is_ordered_set) {
                                ordering_types.first().cloned().unwrap_or_default()
                            } else {
                                input
                            },
                        );
                    }
                }
                Ok(template
                    .with_ordering(if has_enums { ordering_types.len() } else { 0 })
                    .with_ordering_types(ordering_types, &control))
            }
            _ => Ok(AggregateAccumulatorTemplate::generic()),
        })
        .collect()
}

pub fn instantiate_aggregate_accumulators(
    templates: &[AggregateAccumulatorTemplate],
    budget_bytes: usize,
) -> Result<Vec<AggregateAccumulator>, SQLError> {
    let mut accumulators = Vec::with_capacity(templates.len());
    for template in templates {
        match template.instantiate(budget_bytes) {
            Ok(accumulator) => accumulators.push(accumulator),
            Err(error) => {
                return super::state::with_cleanup(
                    Err(error),
                    super::state::close_accumulators(&mut accumulators),
                )
            }
        }
    }
    Ok(accumulators)
}

pub fn observe_aggregate(
    acc: &mut AggregateAccumulator,
    name: &str,
    args: &[ScalarExpr],
    distinct: bool,
    order_by: &[ScalarOrder],
    ctx: &ScalarEvalContext<'_>,
) -> Result<(), SQLError> {
    let enums = ctx
        .function_hook()
        .and_then(uqa_sql::expr::EngineHook::enum_labels);
    if acc.is_registered() {
        let values = uqa_sql::expr::enums::render_host_arguments(
            ctx.function_hook()
                .and_then(uqa_sql::expr::EngineHook::enum_labels),
            &aggregate_input_values(args, ctx)?,
        )?;
        let mut sort_keys: Vec<super::ordering::AggregateSortKey> =
            Vec::with_capacity(order_by.len());
        for ob in order_by {
            let v = eval_scalar(&ob.expr, ctx)?;
            sort_keys.push(super::ordering::AggregateSortKey::ordered(v, ob));
        }
        if distinct {
            return acc
                .buffers_mut()
                .distinct
                .insert(&Value::List(values), sort_keys, enums);
        }
        acc.observe_registered(values, sort_keys, enums)?;
        return Ok(());
    }

    let operation = acc
        .operation
        .or_else(|| AggregateOperation::resolve(name, None));
    let value = input_value(operation, args, order_by, ctx)?;
    observe_builtin_aggregate_value(acc, &value, distinct, order_by, ctx)
}

/// The accumulator's state plan decides whether a NULL input reaches the aggregate.
pub fn observe_builtin_aggregate_value(
    acc: &mut AggregateAccumulator,
    value: &Value,
    distinct: bool,
    order_by: &[ScalarOrder],
    ctx: &ScalarEvalContext<'_>,
) -> Result<(), SQLError> {
    let enums = ctx
        .function_hook()
        .and_then(uqa_sql::expr::EngineHook::enum_labels);
    let mut sort_keys: Vec<super::ordering::AggregateSortKey> = Vec::with_capacity(order_by.len());
    for ob in order_by {
        let v = eval_scalar(&ob.expr, ctx)?;
        sort_keys.push(super::ordering::AggregateSortKey::ordered(v, ob));
    }
    if distinct {
        if acc.admits_null_input() || !matches!(value, Value::Null) {
            acc.buffers_mut().distinct.insert(value, sort_keys, enums)?;
        }
        return Ok(());
    }
    if order_by.is_empty() {
        acc.observe_with_enum_catalog(value, enums)
    } else {
        acc.observe_with_sort_keys(value, sort_keys, enums)
    }
}

pub fn is_json_array_aggregate(name: &str) -> bool {
    AggregateOperation::resolve(name, None).is_some_and(AggregateOperation::is_json_array)
}

/// The transition-function error of `json_object_agg` and `jsonb_object_agg` for a NULL key.
pub(super) fn json_object_aggregate_null_key(operation: AggregateOperation) -> SQLError {
    if operation == AggregateOperation::JSONBObjectAggregate {
        SQLError::Routine {
            sqlstate: "22023".into(),
            message: "field name must not be null".into(),
        }
    } else {
        SQLError::Routine {
            sqlstate: "22004".into(),
            message: "null value not allowed for object key".into(),
        }
    }
}

pub fn is_json_object_aggregate(name: &str) -> bool {
    AggregateOperation::resolve(name, None).is_some_and(AggregateOperation::is_json_object)
}

pub fn is_ordered_set_aggregate(name: &str) -> bool {
    AggregateOperation::resolve(name, None).is_some_and(AggregateOperation::is_ordered_set)
}
