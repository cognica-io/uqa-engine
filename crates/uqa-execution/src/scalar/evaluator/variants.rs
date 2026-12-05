//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep variant-local temporaries out of the recursive scalar dispatch frame.

use super::{
    eval_scalar_inner, evaluate_items, evaluate_qualified_whole_row, execute_exists_subquery,
    ordinary_output, plain, Produced, ProductionControl, ProductionVec, SQLError,
    ScalarEvalContext, ScalarExpr, Value,
};
use crate::scalar::state::{
    ColumnSlot, ConstantCast, ContextSchema, OperandMetadata, RowCast, SchemaSlot,
};
use std::sync::OnceLock;
use uqa_sql::ast::BinaryOp;
use uqa_sql::expr::RowLookup;
use uqa_sql::expr::{
    cast_value_with_resolution_with_control, cast_value_with_scoped_resolution,
    eval_typed_binary_values_with_engine, truthy,
};

pub(super) fn array(
    items: &[ScalarExpr],
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let schema = context.row_schema();
    let hook = context.function_hook();
    let slot = context.array_constructor(items);
    let construct = |element: Option<&uqa_sql::ColumnType>| {
        uqa_sql::expr::construct_array_with_control(items.len(), element, control, |i| {
            eval_scalar_inner(&items[i], context, control)
        })
    };
    if let Some(element) = slot.and_then(|slot| slot.get(schema, hook)) {
        return construct(element.as_deref());
    }
    let observation = type_observation(
        context,
        slot.is_some_and(super::super::state::ArrayConstructorState::is_empty),
    );
    let element = context.with_type_schema(|schema| {
        observation.array_input(items, schema, context.params(), control)
    })?;
    let value = construct(element.as_deref())?;
    if let (Some(slot), Some(scope)) = (slot, observation.finish()) {
        slot.publish(element, schema, scope);
    }
    Ok(value)
}

pub(super) fn row(
    items: &[ScalarExpr],
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let state = context.row_constructor(items);
    if let Some(descriptor) =
        state.and_then(|state| state.reusable(context.row_schema(), context.function_hook()))
    {
        let values = evaluate_items(items, context, control)?;
        let row = match descriptor.as_deref() {
            Some(descriptor) => {
                uqa_core::RowValue::typed_shared_with_control(values, descriptor.clone(), control)?
            }
            None => uqa_core::RowValue::new_with_control(values, control)?,
        };
        return finish_row(row, control);
    }
    let observation = type_observation(
        context,
        state.is_some_and(super::super::state::RowConstructorState::observe),
    );
    let mut fields = ProductionVec::new(*control);
    fields.reserve(items.len())?;
    let mut complete = true;
    for item in items {
        let field = context.with_type_schema(|schema| {
            observation.record_field(item, schema, context.params(), control)
        })?;
        if let Some(field) = field {
            fields.push_copy(field)?;
        } else {
            complete = false;
        }
    }
    let values = evaluate_items(items, context, control)?;
    let row = if complete {
        let fields = fields.finish()?;
        if let Some(descriptor) = state.and_then(|state| state.shared(&fields)) {
            drop(fields);
            uqa_core::RowValue::typed_shared_with_control(values, descriptor, control)?
        } else {
            uqa_core::RowValue::typed_with_control(values, fields, control)?
        }
    } else {
        uqa_core::RowValue::new_with_control(values, control)?
    };
    if let Some(state) = state {
        state.remember(
            row.descriptor(),
            context.row_schema(),
            observation.finish(),
            control,
        )?;
    }
    finish_row(row, control)
}

fn finish_row(
    row: Produced<uqa_core::RowValue>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let (row, memory) = row.into_parts();
    control.finish(Value::Row(row), memory).map_err(Into::into)
}

fn type_observation<'a>(
    context: &ScalarEvalContext<'a>,
    retain: bool,
) -> uqa_sql::type_resolution::ScalarTypeObservation<'a> {
    #[cfg(test)]
    super::super::state::CONSTRUCTOR_OBSERVATIONS.with(|count| count.set(count.get() + 1));
    if retain {
        uqa_sql::type_resolution::ScalarTypeObservation::new(context.function_hook())
    } else {
        uqa_sql::type_resolution::ScalarTypeObservation::live(context.function_hook())
    }
}

fn operand_type(
    expression: &ScalarExpr,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<uqa_sql::ColumnType>>, SQLError> {
    context.with_type_schema(|schema| {
        uqa_sql::type_resolution::scalar_operand_type_with_engine_and_control(
            expression,
            schema,
            context.params(),
            context.function_hook(),
            control,
        )
    })
}

fn row_expression_field(
    item: &ScalarExpr,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<uqa_sql::type_resolution::RowExpressionField>, SQLError> {
    context.with_type_schema(|schema| {
        uqa_sql::type_resolution::scalar_row_expression_field_with_control(
            item,
            schema,
            context.params(),
            context.function_hook(),
            control,
        )
    })
}

pub(super) fn binary(
    op: BinaryOp,
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    if let (Some(comparison), Some((left, index))) =
        (op.comparison(), lhs.row_subquery_operands(rhs))
    {
        let runner = context.subquery_runner().ok_or_else(|| {
            SQLError::Unsupported("physical subquery requires a plan runner".into())
        })?;
        let test = |read: &mut dyn FnMut() -> Result<Option<crate::OwnedPhysicalRow>, SQLError>| {
            let mut read = Some(read);
            let mut output = None;
            uqa_sql::expr::eval_typed_row_comparison_pairs_with_control(
                comparison,
                [left.len(); 2],
                control,
                context.function_hook(),
                context.enum_binary_comparison_state(lhs),
                |index| {
                    let item = &left[index];
                    let field = row_expression_field(item, context, control)?;
                    let lhs = eval_scalar_inner(item, context, control)?;
                    if let Some(read) = read.take() {
                        output = read()?;
                        if let Some(row) = &output {
                            uqa_sql::type_resolution::validate_row_subquery_width(
                                left.len(),
                                row.schema.len(),
                            )?;
                        }
                    }
                    let value = output
                        .as_ref()
                        .and_then(|row| row.positional_column(index))
                        .unwrap_or(&Value::Null);
                    Ok([
                        (lhs, field),
                        (
                            control.copy_value(value)?,
                            output.as_ref().and_then(|row| {
                                uqa_sql::type_resolution::RowExpressionField::query_output(
                                    &row.schema,
                                    index,
                                )
                            }),
                        ),
                    ])
                },
            )
        };
        let truth = match context.physical_outer_row() {
            Some((schema, row)) => {
                runner.compare_row_subquery_physical(index, schema, row, context.params(), &test)?
            }
            None => {
                runner.compare_row_subquery(index, context.outer_row(), context.params(), &test)?
            }
        };
        return plain(truth.map_or(Value::Null, Value::Bool), control);
    }
    if let (Some(op), ScalarExpr::Row(left), ScalarExpr::Row(right)) = (op.comparison(), lhs, rhs) {
        let truth = uqa_sql::expr::eval_typed_row_comparison_with_control(
            op,
            left,
            right,
            control,
            context.function_hook(),
            context.enum_binary_comparison_state(lhs),
            |item| {
                let field = row_expression_field(item, context, control)?;
                Ok((eval_scalar_inner(item, context, control)?, field))
            },
        )?;
        return plain(truth.map_or(Value::Null, Value::Bool), control);
    }
    let left = eval_scalar_inner(lhs, context, control)?;
    let right = eval_scalar_inner(rhs, context, control)?;
    binary_values(op, lhs, rhs, &left, &right, context, control)
}

// Value conversion scratch belongs to the completed operands, not to a frame
// that remains live while either operand recursively evaluates another routine.
fn binary_values(
    op: BinaryOp,
    lhs: &ScalarExpr,
    rhs: &ScalarExpr,
    left: &Value,
    right: &Value,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    if op.comparison().is_some() {
        if matches!((left, right), (Value::Row(_), Value::Row(_))) {
            let value = uqa_sql::expr::eval_record_comparison_truth_with_engine(
                op,
                left,
                right,
                control,
                context.function_hook(),
            )?;
            return plain(value.map_or(Value::Null, Value::Bool), control);
        }
        let value = uqa_sql::expr::eval_comparison_truth_with_deferred_state(
            op,
            left,
            right,
            control,
            context.function_hook(),
            || context.enum_binary_comparison_state(lhs),
        )?;
        return plain(value.map_or(Value::Null, Value::Bool), control);
    }
    let integer_width = if uqa_sql::expr::is_arithmetic(op) {
        match (left, right) {
            (Value::Int(_), Value::Int(_)) => {
                let slot = match context.operand_metadata(lhs) {
                    Some(OperandMetadata::Arithmetic { integer, .. }) => Some(integer),
                    _ => None,
                };
                SchemaSlot::with_value(
                    slot,
                    context.row_schema(),
                    control,
                    || {
                        context.with_type_schema(|schema| {
                            uqa_sql::scalar_integer_operation_width_with_control(
                                lhs,
                                rhs,
                                schema,
                                context.params(),
                                control,
                            )
                        })
                    },
                    |width| Ok(*width),
                )?
            }
            (Value::Float(_), _) | (_, Value::Float(_)) => {
                let slot = match context.operand_metadata(lhs) {
                    Some(OperandMetadata::Arithmetic { real, .. }) => Some(real),
                    _ => None,
                };
                let real = SchemaSlot::with_value(
                    slot,
                    context.row_schema(),
                    control,
                    || {
                        context.with_type_schema(|schema| {
                            let is_real = |operand| {
                                uqa_sql::type_resolution::scalar_operand_is_real_with_control(
                                    operand,
                                    schema,
                                    context.params(),
                                    control,
                                )
                            };
                            Ok(is_real(lhs)? && is_real(rhs)?)
                        })
                    },
                    |real| Ok(*real),
                )?;
                if real {
                    let value = uqa_sql::expr::eval_float_arithmetic_with_control(
                        op,
                        left,
                        right,
                        uqa_sql::expr::FloatWidth::Real,
                        control,
                    )?;
                    return plain(value, control);
                }
                None
            }
            _ => None,
        }
    } else {
        None
    };
    eval_typed_binary_values_with_engine(
        op,
        left,
        right,
        integer_width,
        context.function_hook(),
        control,
        |index| operand_type([lhs, rhs][index], context, control),
    )
}

pub(super) fn unary_minus(
    inner: &ScalarExpr,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let slot = match context.operand_metadata(inner) {
        Some(OperandMetadata::Negation(source)) => Some(source),
        _ => None,
    };
    SchemaSlot::with_value(
        slot,
        context.row_schema(),
        control,
        || {
            context.with_type_schema(|schema| {
                uqa_sql::type_resolution::scalar_negation_source_with_control(
                    inner,
                    schema,
                    context.params(),
                    control,
                )
            })
        },
        |source| {
            let value = eval_scalar_inner(inner, context, control)?;
            uqa_sql::type_resolution::ScalarNegationSource::negate_with_control(
                source.as_ref(),
                &value,
                control,
            )
        },
    )
}

pub(super) fn not(
    inner: &ScalarExpr,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let value = eval_scalar_inner(inner, context, control)?;
    if matches!(*value, Value::Null) {
        plain(Value::Null, control)
    } else {
        plain(Value::Bool(!truthy(&value)?), control)
    }
}

pub(super) fn is_null(
    expr: &ScalarExpr,
    negated: bool,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let value = eval_scalar_inner(expr, context, control)?;
    plain(
        Value::Bool(uqa_sql::expr::sql_null_test_with_control(
            &value,
            negated,
            context.function_hook(),
            control,
        )?),
        control,
    )
}

pub(super) fn cast(
    expr: &ScalarExpr,
    ty: &str,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    if let Some(slot) = context.row_cast(expr) {
        return row_cast(expr, ty, context, control, slot);
    }
    let Some(constant) = context.constant_cast(expr) else {
        return convert(expr, ty, context, control, false).map(|converted| converted.value);
    };
    match constant.get() {
        Some(ConstantCast::Retained(value)) => control.copy_value(value).map_err(Into::into),
        Some(ConstantCast::PerEvaluation) => {
            convert(expr, ty, context, control, false).map(|converted| converted.value)
        }
        None => {
            let CastEvaluation {
                source,
                value: converted,
                ..
            } = convert(expr, ty, context, control, false)?;
            // A concurrent first evaluation sets the same conversion of the same literal.
            let _ = constant.set(
                if immutable_constant_cast(expr, source.as_deref().map(String::as_str), ty) {
                    ConstantCast::Retained((*converted).clone())
                } else {
                    ConstantCast::PerEvaluation
                },
            );
            Ok(converted)
        }
    }
}

fn row_cast(
    expr: &ScalarExpr,
    ty: &str,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
    slot: &OnceLock<RowCast>,
) -> Result<Produced<Value>, SQLError> {
    if let Some(state) = slot.get() {
        let (RowCast::Resolved { schema, .. }
        | RowCast::Source { schema, .. }
        | RowCast::Catalog { schema, .. }) = state;
        if super::super::state::same_schema(schema.as_ref(), context.row_schema()) {
            let value = eval_scalar_inner(expr, context, control)?;
            return match state {
                RowCast::Resolved {
                    conversion, source, ..
                } => conversion.evaluate_with_catalog(
                    &value,
                    source,
                    ty,
                    context.function_hook(),
                    control,
                ),
                RowCast::Catalog {
                    conversion, source, ..
                } => conversion
                    .evaluate(
                        &value,
                        source.as_deref().map(String::as_str),
                        ty,
                        context.function_hook(),
                        control,
                    )
                    .unwrap_or_else(|| {
                        cast_value_with_resolution_with_control(
                            &value,
                            source.as_deref().map(String::as_str),
                            ty,
                            context.function_hook(),
                            control,
                        )
                        .map(|(value, _)| value)
                    }),
                RowCast::Source { source, .. } => cast_value_with_resolution_with_control(
                    &value,
                    source.as_deref().map(String::as_str),
                    ty,
                    context.function_hook(),
                    control,
                )
                .map(|(value, _)| value),
            };
        }
    }
    let CastEvaluation {
        source,
        value: converted,
        resolved,
        catalog,
    } = convert(expr, ty, context, control, slot.get().is_none())?;
    if slot.get().is_none() {
        // The operand and shared schema determine source spelling without consulting a catalog or executing a callback. Parameter-dependent roots have no slot. Builtin selections and explicitly certified catalog scopes may retain descriptors; every row still performs conversion and live callbacks.
        let state = match (source, resolved, catalog) {
            (Some(source), Some(conversion), _)
                if uqa_sql::type_resolution::pg_catalog_builtin_type(ty).is_some()
                    && uqa_sql::type_resolution::pg_catalog_builtin_type(&source).is_some() =>
            {
                RowCast::Resolved {
                    conversion,
                    source,
                    schema: context.row_schema().cloned(),
                }
            }
            (source, _, Some(conversion)) => RowCast::Catalog {
                conversion,
                source,
                schema: context.row_schema().cloned(),
            },
            (source, _, None) => RowCast::Source {
                source,
                schema: context.row_schema().cloned(),
            },
        };
        let _ = slot.set(state);
    }
    Ok(converted)
}

struct CastEvaluation {
    source: Option<Produced<String>>,
    value: Produced<Value>,
    resolved: Option<uqa_sql::expr::ResolvedCast>,
    catalog: Option<Box<uqa_sql::expr::RetainedCatalogCast>>,
}

fn convert(
    expr: &ScalarExpr,
    ty: &str,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
    retain_catalog: bool,
) -> Result<CastEvaluation, SQLError> {
    #[cfg(test)]
    crate::scalar::state::CAST_TYPE_RESOLUTIONS.with(|count| count.set(count.get() + 1));
    let source_ty = context.with_type_schema(|schema| {
        uqa_sql::type_resolution::scalar_cast_source_type_name_with_control(
            expr,
            schema,
            context.params(),
            control,
        )
    })?;
    let value = eval_scalar_inner(expr, context, control)?;
    let converted = if retain_catalog {
        cast_value_with_scoped_resolution(
            &value,
            source_ty.as_deref().map(String::as_str),
            ty,
            context.function_hook(),
            control,
        )?
    } else {
        let (value, resolved) = cast_value_with_resolution_with_control(
            &value,
            source_ty.as_deref().map(String::as_str),
            ty,
            context.function_hook(),
            control,
        )?;
        uqa_sql::expr::ScopedCastResult {
            value,
            resolved,
            catalog: None,
        }
    };
    Ok(CastEvaluation {
        source: source_ty,
        value: converted.value,
        resolved: converted.resolved,
        catalog: converted.catalog,
    })
}

/// A literal's conversion can be retained for the rest of the execution only when no evaluation could convert it differently: the target is spelled in `pg_catalog`, which `search_path` cannot redirect, both types are builtin scalars, and the cast reads neither a catalog descriptor nor a session setting.
fn immutable_constant_cast(operand: &ScalarExpr, source: Option<&str>, target: &str) -> bool {
    let (ScalarExpr::Literal(operand) | ScalarExpr::TypedLiteral { value: operand, .. }) = operand
    else {
        return false;
    };
    if uqa_sql::expr::composites::literal::contains_records(operand)
        || uqa_sql::expr::datums::contains_datum(operand)
    {
        return false;
    }
    let Some(target) = uqa_sql::type_resolution::pg_catalog_builtin_type(target) else {
        return false;
    };
    if !uqa_sql::type_resolution::immutable_cast_type(&target) {
        return false;
    }
    source.is_none_or(|source| {
        uqa_sql::ColumnType::from_sql_name(source).is_ok_and(|source| {
            uqa_sql::type_resolution::immutable_cast_type(&source)
                && uqa_sql::type_resolution::cast_volatility(&source, &target)
                    == uqa_sql::ast::FunctionVolatility::Immutable
        })
    })
}

pub(super) fn column(
    expression: &ScalarExpr,
    name: &str,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let retained = context.column_slot(expression);
    if let Some(value) = retained.and_then(|slot| retained_value(slot, context)) {
        return control.copy_value(value).map_err(Into::into);
    }
    #[cfg(test)]
    crate::scalar::state::COLUMN_NAME_LOOKUPS.with(|count| count.set(count.get() + 1));
    if context.row_schema().is_some_and(|schema| {
        !schema.has_unqualified_column(name)
            && !schema.column_is_ambiguous(name)
            && schema.has_qualifier(name)
    }) {
        return ordinary_output(evaluate_qualified_whole_row(name, context), control);
    }
    let value = context
        .sql_context()
        .column_value_with_control(name, control)?;
    let context_schema = context
        .row_schema()
        .map_or(ContextSchema::Absent, |schema| {
            ContextSchema::Shared(schema.clone())
        });
    retain_key(retained, context, context_schema, |row| {
        row.column_key(name)
    });
    Ok(value)
}

pub(super) fn qualified_column(
    expression: &ScalarExpr,
    qualifier: &str,
    column: &str,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let retained = context.column_slot(expression);
    if let Some(value) = retained.and_then(|slot| retained_value(slot, context)) {
        return control.copy_value(value).map_err(Into::into);
    }
    #[cfg(test)]
    crate::scalar::state::COLUMN_NAME_LOOKUPS.with(|count| count.set(count.get() + 1));
    let value = context
        .sql_context()
        .qualified_column_value_with_control(qualifier, column, control)?;
    retain_key(retained, context, ContextSchema::Unused, |row| {
        row.qualified_column_key(qualifier, column)
    });
    Ok(value)
}

/// Retain the key the rows' schema resolves a reference to. The reference named one unambiguous column of these rows, so later rows whose schema shares the index read the key without resolving the name again.
fn retain_key(
    slot: Option<&OnceLock<ColumnSlot>>,
    context: &ScalarEvalContext<'_>,
    context_schema: ContextSchema,
    key: impl FnOnce(&dyn RowLookup) -> Option<usize>,
) {
    if let (Some(slot), Some(row)) = (slot, context.row_lookup()) {
        if let Some(schema) = row.resolution_schema() {
            let _ = slot.set(ColumnSlot {
                context_schema,
                row_schema: schema.clone(),
                key_space: row.key_space(),
                key: key(row),
            });
        }
    }
}

/// The value of a reference whose key was retained for rows of the schema the row now reads, under the schema the context now carries.
fn retained_value<'a>(
    slot: &OnceLock<ColumnSlot>,
    context: &ScalarEvalContext<'a>,
) -> Option<&'a Value> {
    let resolved = slot.get()?;
    let row = context.row_lookup()?;
    if row.key_space() != resolved.key_space
        || !row.resolution_schema()?.shares_index(&resolved.row_schema)
    {
        return None;
    }
    match (&resolved.context_schema, context.row_schema()) {
        (ContextSchema::Unused, _) | (ContextSchema::Absent, None) => {}
        (ContextSchema::Shared(retained), Some(current)) if current.shares_index(retained) => {}
        _ => return None,
    }
    Some(
        resolved
            .key
            .and_then(|key| row.keyed_value(key))
            .unwrap_or(&crate::batch::NULL_VALUE),
    )
}

pub(super) fn exists(
    subquery: super::SubqueryId,
    negated: bool,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let exists = execute_exists_subquery(subquery, context)?;
    plain(Value::Bool(if negated { !exists } else { exists }), control)
}

pub(super) fn in_subquery(
    expr: &ScalarExpr,
    subquery: super::SubqueryId,
    negated: bool,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    let needle = eval_scalar_inner(expr, context, control)?;
    let mut can_hash = |output: Option<&uqa_sql::ColumnType>| {
        let Some(output) = output else {
            return Ok(false);
        };
        let input = operand_type(expr, context, control)?;
        Ok(input.as_ref().is_some_and(|input| {
            uqa_sql::type_resolution::equality_types_share_hash_key(input, output)
        }))
    };
    let found = super::execute_in_subquery(
        subquery,
        crate::scalar::SubqueryNeedle {
            value: &needle,
            engine: context.function_hook(),
            control: *control,
            can_hash: &mut can_hash,
        },
        context,
    )?;
    plain(
        found.map_or(Value::Null, |found| {
            Value::Bool(if negated { !found } else { found })
        }),
        control,
    )
}
