//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in aggregate finalization and percentile/statistical helpers.

use super::ordered_buffer::OrderedRows;
use super::{
    cast_value, core_value_to_json, value_as_f64, AggregateAccumulator, AggregateOperation,
    AggregateValueBuffer, AggregateValueRecord, DecimalValue, RegisteredAggregateRecord, SQLError,
    ScalarExpr, Value,
};
use uqa_core::ArrayValue;
use uqa_sql::expr::enums::EnumLabelCatalog;
use uqa_sql::expr::value_to_json_text_with_catalog;

pub fn aggregate_value(
    name: &str,
    acc: &AggregateAccumulator,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Value, SQLError> {
    aggregate_value_with_args(name, acc, &[], enums)
}

/// Finalize a built-in aggregate. JSON aggregates call their inputs' output functions, so enum inputs render through `enums`.
pub fn aggregate_value_with_args(
    name: &str,
    acc: &AggregateAccumulator,
    args: &[ScalarExpr],
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Value, SQLError> {
    current_result(
        name,
        AggregateOperation::resolve(name, None),
        acc,
        args,
        enums,
    )
}

pub(crate) fn current_aggregate_value(
    name: &str,
    acc: &AggregateAccumulator,
    args: &[ScalarExpr],
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Value, SQLError> {
    current_result(name, acc.operation, acc, args, enums)
}

fn current_result(
    name: &str,
    operation: Option<AggregateOperation>,
    acc: &AggregateAccumulator,
    args: &[ScalarExpr],
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Value, SQLError> {
    let buffers = acc.buffers();
    let inputs = AggregateInputs {
        values: buffers.values.input(),
        distinct: buffers.distinct.values.input(),
        registered: buffers.registered_ordered.input(),
    };
    finalize_aggregate(name, operation, acc, args, enums, inputs)
}

struct AggregateInputs<'a> {
    values: OrderedRows<'a, AggregateValueRecord>,
    distinct: OrderedRows<'a, AggregateValueRecord>,
    registered: OrderedRows<'a, RegisteredAggregateRecord>,
}

/// Own the resident inputs of a completed group while leaving host state available for cleanup.
pub(super) fn finish_aggregate(
    name: &str,
    acc: &mut AggregateAccumulator,
    args: &[ScalarExpr],
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Value, SQLError> {
    let (values, distinct, registered) = acc
        .existing_buffers_mut()
        .map(|buffers| {
            (
                std::mem::take(&mut buffers.values.rows),
                std::mem::take(&mut buffers.distinct.values.rows),
                std::mem::take(&mut buffers.registered_ordered.rows),
            )
        })
        .unwrap_or_default();
    let buffers = acc.buffers();
    let inputs = AggregateInputs {
        values: buffers.values.with_rows(values),
        distinct: buffers.distinct.values.with_rows(distinct),
        registered: buffers.registered_ordered.with_rows(registered),
    };
    finalize_aggregate(name, acc.operation, acc, args, enums, inputs)
}

#[expect(
    clippy::too_many_lines,
    reason = "preserves aggregate NULL and type order"
)]
fn finalize_aggregate(
    name: &str,
    operation: Option<AggregateOperation>,
    acc: &AggregateAccumulator,
    args: &[ScalarExpr],
    enums: Option<&dyn EnumLabelCatalog>,
    inputs: AggregateInputs<'_>,
) -> Result<Value, SQLError> {
    use AggregateOperation as Op;
    let buffers = acc.buffers();
    if !buffers.distinct.is_empty() {
        let budget = buffers.distinct.values.budget_bytes;
        let mut unique = acc.replay_with_budget(budget)?;
        unique.operation = operation;
        unique.extrema.clone_from(&acc.extrema);
        let result = buffers
            .distinct
            .for_each_input(inputs.distinct, enums, |value| {
                if acc.is_registered() {
                    let Value::List(arguments) = value else {
                        return Err(SQLError::Internal(
                            "registered DISTINCT input is not an argument tuple".into(),
                        ));
                    };
                    unique.observe_registered(arguments.clone(), Vec::new(), enums)
                } else {
                    unique.observe_with_enum_catalog(value, enums)
                }
            })
            .and_then(|()| finish_aggregate(name, &mut unique, args, enums));
        return super::state::with_cleanup(result, unique.close());
    }
    if let Some(value) = acc.registered_value(inputs.registered, enums) {
        return value;
    }
    if !acc.transition.plan().retains_values() && buffers.values.next_sequence != 0 {
        let mut ordered = AggregateAccumulator::from_plan(acc.transition.plan());
        ordered.operation = operation;
        ordered.extrema.clone_from(&acc.extrema);
        inputs.values.for_each_ordered(enums, |record| {
            ordered.observe_with_enum_catalog(&record.value, enums)
        })?;
        return finish_aggregate(name, &mut ordered, args, enums);
    }
    let operation =
        operation.ok_or_else(|| SQLError::UnknownFunction(format!("aggregate `{name}`")))?;
    let value = match operation {
        Op::Count => Value::Int(
            i64::try_from(acc.count())
                .map_err(|_| SQLError::TypeMismatch("aggregate count exceeds BIGINT".into()))?,
        ),
        Op::Sum => {
            let state = acc.sum();
            if acc.count() == 0 {
                Value::Null
            } else if let Some(sum) = state.interval_result()? {
                Value::Temporal(sum.value())
            } else if state.numeric_inputs.decimal_without_float() {
                state
                    .decimal_sum
                    .clone()
                    .map_or(Value::Null, Value::Decimal)
            } else if state.numeric_inputs.all_integers() {
                Value::Int(i64::try_from(state.integer_sum).map_err(|_| {
                    SQLError::TypeMismatch("integer aggregate result exceeds BIGINT".into())
                })?)
            } else {
                Value::Float(state.sum)
            }
        }
        Op::Average => {
            let state = acc.sum();
            if acc.count() == 0 {
                Value::Null
            } else if let Some(sum) = state.interval_result()? {
                // `interval_avg` divides the sum by the count as a double precision factor.
                Value::Temporal(sum.divide(acc.count() as f64)?.value())
            } else if state.numeric_inputs.decimal_without_float() {
                let divisor = DecimalValue::from_i64(i64::try_from(acc.count()).map_err(|_| {
                    SQLError::TypeMismatch("aggregate count exceeds BIGINT".into())
                })?);
                let average = state
                    .decimal_sum
                    .as_ref()
                    .and_then(|sum| sum.checked_div_postgres(&divisor))
                    .ok_or_else(|| SQLError::TypeMismatch("decimal AVG overflow".into()))?;
                Value::Decimal(average)
            } else if state.numeric_inputs.all_integers() {
                let sum = DecimalValue::from_i128(state.integer_sum)
                    .ok_or_else(|| SQLError::TypeMismatch("integer AVG overflow".into()))?;
                let divisor =
                    DecimalValue::from_i128(i128::from(acc.count())).ok_or_else(|| {
                        SQLError::TypeMismatch("aggregate count exceeds NUMERIC".into())
                    })?;
                let average = sum
                    .checked_div_postgres(&divisor)
                    .ok_or_else(|| SQLError::TypeMismatch("integer AVG overflow".into()))?;
                Value::Decimal(average)
            } else {
                Value::Float(state.sum / acc.count() as f64)
            }
        }
        Op::Minimum => acc.min().cloned().unwrap_or(Value::Null),
        Op::Maximum => acc.max().cloned().unwrap_or(Value::Null),
        Op::StringAggregate => super::string_agg::finish(inputs.values, enums)?,
        Op::ArrayAggregate => {
            let ordered_values = inputs.values.ordered_values(enums)?;
            if ordered_values.is_empty() {
                return Ok(Value::Null);
            }
            if let super::AggregateStatePlan::BufferedArrays = acc.transition.plan() {
                return super::array_inputs::ArrayInputShape::stack(ordered_values, enums);
            }
            ArrayValue::try_new(ordered_values)
                .map(Value::Array)
                .ok_or_else(|| SQLError::Routine {
                    sqlstate: "2202E".into(),
                    message: "cannot accumulate arrays of different dimensionality".into(),
                })?
        }
        Op::JSONAggregate | Op::JSONBAggregate => {
            let ordered_values = inputs.values.ordered_values(enums)?;
            if ordered_values.is_empty() {
                return Ok(Value::Null);
            }
            let text = format!(
                "[{}]",
                ordered_values
                    .iter()
                    .map(|value| value_to_json_text_with_catalog(value, enums))
                    .collect::<Result<Vec<_>, SQLError>>()?
                    .join(", ")
            );
            if operation == Op::JSONBAggregate {
                cast_value(&Value::Str(text), "jsonb")?
            } else {
                Value::Json(text)
            }
        }
        Op::JSONObjectAggregate | Op::JSONBObjectAggregate => {
            let ordered_values = inputs.values.ordered_values(enums)?;
            let mut fields = Vec::with_capacity(ordered_values.len());
            for value in ordered_values {
                let Value::List(pair) = value else {
                    return Err(SQLError::Internal(
                        "JSON object aggregate retained a non-pair value".into(),
                    ));
                };
                if pair.len() != 2 {
                    return Err(SQLError::Internal(
                        "JSON object aggregate retained a malformed pair".into(),
                    ));
                }
                if matches!(pair[0], Value::Null) {
                    return Err(super::rewrite::json_object_aggregate_null_key(operation));
                }
                let key =
                    serde_json::Value::String(aggregate_json_key_with_catalog(&pair[0], enums)?)
                        .to_string();
                fields.push((key, value_to_json_text_with_catalog(&pair[1], enums)?));
            }
            if fields.is_empty() {
                Value::Null
            } else if operation == Op::JSONBObjectAggregate {
                let text = fields
                    .into_iter()
                    .map(|(key, value)| format!("{key}:{value}"))
                    .collect::<Vec<_>>()
                    .join(",");
                cast_value(&Value::Str(format!("{{{text}}}")), "jsonb")?
            } else {
                let text = fields
                    .into_iter()
                    .map(|(key, value)| format!("{key} : {value}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                Value::Json(format!("{{ {text} }}"))
            }
        }
        Op::BoolAnd | Op::Every => match acc.bool_and() {
            Some(b) => Value::Bool(b),
            None => Value::Null,
        },
        Op::BoolOr => match acc.bool_or() {
            Some(b) => Value::Bool(b),
            None => Value::Null,
        },
        Op::StandardDeviation | Op::SampleStandardDeviation => {
            if acc.statistics().count < 2 {
                return Ok(Value::Null);
            }
            statistical_standard_deviation(acc.statistics(), true)?
        }
        Op::PopulationStandardDeviation => {
            if acc.statistics().count == 0 {
                return Ok(Value::Null);
            }
            statistical_standard_deviation(acc.statistics(), false)?
        }
        Op::Variance | Op::SampleVariance => {
            if acc.statistics().count < 2 {
                return Ok(Value::Null);
            }
            statistical_variance(acc.statistics(), true)?
        }
        Op::PopulationVariance => {
            if acc.statistics().count == 0 {
                return Ok(Value::Null);
            }
            statistical_variance(acc.statistics(), false)?
        }
        Op::ContinuousPercentile => {
            let frac = percentile_fraction(args)?;
            percentile_cont_with_catalog(inputs.values, frac, enums)?
                .map_or(Value::Null, Value::Float)
        }
        Op::DiscretePercentile => {
            let frac = percentile_fraction(args)?;
            percentile_disc_with_catalog(inputs.values, frac, enums)?.unwrap_or(Value::Null)
        }
        Op::Mode => mode_value_with_catalog(inputs.values, enums)?,
    };
    Ok(value)
}

pub fn percentile_fraction(args: &[ScalarExpr]) -> Result<f64, SQLError> {
    let fraction = match args.first() {
        Some(
            ScalarExpr::Literal(Value::Float(f))
            | ScalarExpr::TypedLiteral {
                value: Value::Float(f),
                ..
            },
        ) => *f,
        Some(
            ScalarExpr::Literal(Value::Int(n))
            | ScalarExpr::TypedLiteral {
                value: Value::Int(n),
                ..
            },
        ) => *n as f64,
        Some(
            ScalarExpr::Literal(Value::Decimal(d))
            | ScalarExpr::TypedLiteral {
                value: Value::Decimal(d),
                ..
            },
        ) => d.to_f64().ok_or_else(|| {
            SQLError::TypeMismatch("percentile fraction is outside floating-point range".into())
        })?,
        Some(value) => {
            return Err(SQLError::TypeMismatch(format!(
                "percentile fraction must be a numeric literal, got {value:?}"
            )))
        }
        None => {
            return Err(SQLError::BadArity {
                name: "percentile".into(),
                expected: "fraction argument".into(),
                actual: 0,
            })
        }
    };
    if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
        return Err(SQLError::TypeMismatch(format!(
            "percentile fraction must be between 0 and 1, got {fraction}"
        )));
    }
    Ok(fraction)
}

pub fn aggregate_json_key(value: &Value) -> Result<String, SQLError> {
    aggregate_json_key_with_catalog(value, None)
}

pub fn aggregate_json_key_with_catalog(
    value: &Value,
    catalog: Option<&dyn EnumLabelCatalog>,
) -> Result<String, SQLError> {
    uqa_sql::expr::validate_json_object_key_type_with_catalog(value, catalog)?;
    Ok(match value {
        Value::Datum(datum) => {
            let value = uqa_sql::expr::datums::read_with_value_catalog_and_control(
                datum,
                catalog,
                &uqa_core::memory::ProductionControl::uncontrolled(),
            )?;
            return aggregate_json_key_with_catalog(&value, catalog);
        }
        Value::Null | Value::Void => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Decimal(d) => d.to_sql_string(),
        Value::Str(s) => s.clone(),
        Value::FixedChar(s) => s.trim_end_matches(' ').to_string(),
        Value::Extension(_) => return Err(uqa_sql::expr::missing_type_output()),
        Value::Enum(value) => uqa_sql::expr::enums::enum_label_text(catalog, value)?,
        Value::Bytes(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        Value::Json(text) | Value::JsonB(text) => text.clone(),
        Value::Temporal(_)
        | Value::Array(_)
        | Value::LegacyVector(_)
        | Value::BitString(_)
        | Value::TupleIdentifier(_)
        | Value::LogSequenceNumber(_) => uqa_sql::expr::value_to_string(value)?,
        Value::List(_) | Value::Row(_) | Value::Record(_) | Value::Map(_) => {
            serde_json::to_string(&core_value_to_json(value)?).map_err(|error| {
                SQLError::Internal(format!("cannot render JSON object aggregate key: {error}"))
            })?
        }
    })
}

fn statistical_variance(
    accumulator: &super::transitions::StatisticsState,
    sample: bool,
) -> Result<Value, SQLError> {
    if accumulator.has_float {
        let divisor = if sample {
            accumulator.count as f64 - 1.0
        } else {
            accumulator.count as f64
        };
        return Ok(Value::Float(accumulator.m2 / divisor));
    }
    numeric_statistical_variance(accumulator, sample).map(Value::Decimal)
}

fn statistical_standard_deviation(
    accumulator: &super::transitions::StatisticsState,
    sample: bool,
) -> Result<Value, SQLError> {
    if accumulator.has_float {
        let divisor = if sample {
            accumulator.count as f64 - 1.0
        } else {
            accumulator.count as f64
        };
        return Ok(Value::Float((accumulator.m2 / divisor).sqrt()));
    }
    let variance = numeric_statistical_variance(accumulator, sample)?;
    if variance.is_nan() {
        return Ok(Value::Decimal(variance));
    }
    let scale = variance
        .display_scale()
        .ok_or_else(|| SQLError::TypeMismatch("numeric standard deviation is not finite".into()))?;
    variance
        .sqrt_to_scale(scale)
        .map(Value::Decimal)
        .ok_or_else(|| SQLError::TypeMismatch("numeric standard deviation is undefined".into()))
}

fn numeric_statistical_variance(
    accumulator: &super::transitions::StatisticsState,
    sample: bool,
) -> Result<DecimalValue, SQLError> {
    let count = DecimalValue::from_i128(i128::from(accumulator.count))
        .ok_or_else(|| SQLError::TypeMismatch("statistical aggregate count overflow".into()))?;
    let sum = accumulator.sum.as_ref().ok_or_else(|| {
        SQLError::Internal("numeric statistical aggregate omitted its sum".into())
    })?;
    let sum_squares = accumulator.sum_squares.as_ref().ok_or_else(|| {
        SQLError::Internal("numeric statistical aggregate omitted its square sum".into())
    })?;
    let numerator = count
        .checked_mul(sum_squares)
        .and_then(|total| {
            sum.checked_mul(sum)
                .and_then(|square| total.checked_sub(&square))
        })
        .ok_or_else(|| SQLError::TypeMismatch("numeric statistical result overflow".into()))?;
    if numerator <= DecimalValue::from_i64(0) && !accumulator.nonzero_deviation {
        return Ok(DecimalValue::from_i64(0));
    }
    let denominator = if sample {
        let count_minus_one = DecimalValue::from_i128(i128::from(accumulator.count - 1))
            .ok_or_else(|| SQLError::TypeMismatch("statistical aggregate count overflow".into()))?;
        count.checked_mul(&count_minus_one)
    } else {
        count.checked_mul(&count)
    }
    .ok_or_else(|| SQLError::TypeMismatch("numeric statistical divisor overflow".into()))?;
    let variance = numerator
        .checked_div_postgres(&denominator)
        .ok_or_else(|| SQLError::TypeMismatch("numeric statistical division failed".into()))?;
    if variance <= DecimalValue::from_i64(0) {
        return variance.checked_sub(&variance).ok_or_else(|| {
            SQLError::TypeMismatch("numeric statistical zero normalization failed".into())
        });
    }
    Ok(variance)
}

pub fn percentile_cont(values: &AggregateValueBuffer, frac: f64) -> Result<Option<f64>, SQLError> {
    percentile_cont_with_catalog(values.input(), frac, None)
}

fn percentile_cont_with_catalog(
    values: OrderedRows<'_, AggregateValueRecord>,
    frac: f64,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Option<f64>, SQLError> {
    if values.buffer.next_sequence == 0 {
        return Ok(None);
    }
    let position = frac * (values.buffer.next_sequence as f64 - 1.0);
    let low = position.floor() as u64;
    let high = position.ceil() as u64;
    let mut low_value = None;
    let mut high_value = None;
    let mut index = 0_u64;
    values.for_each_ordered(enums, |record| {
        if index == low || index == high {
            let value = super::observation::read(&record.value, enums)?;
            let value = value_as_f64(&value)?;
            if index == low {
                low_value = Some(value);
            }
            if index == high {
                high_value = Some(value);
            }
        }
        index = index
            .checked_add(1)
            .ok_or_else(|| SQLError::Internal("percentile aggregate index overflow".into()))?;
        Ok(())
    })?;
    let low_value = low_value.ok_or_else(|| {
        SQLError::Internal("percentile lower value missing from aggregate spill".into())
    })?;
    let high_value = high_value.ok_or_else(|| {
        SQLError::Internal("percentile upper value missing from aggregate spill".into())
    })?;
    let weight = position - low as f64;
    Ok(Some(low_value * (1.0 - weight) + high_value * weight))
}

pub fn percentile_disc(
    values: &AggregateValueBuffer,
    frac: f64,
) -> Result<Option<Value>, SQLError> {
    percentile_disc_with_catalog(values.input(), frac, None)
}

fn percentile_disc_with_catalog(
    values: OrderedRows<'_, AggregateValueRecord>,
    frac: f64,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Option<Value>, SQLError> {
    if values.buffer.next_sequence == 0 {
        return Ok(None);
    }
    let rank = ((frac * values.buffer.next_sequence as f64).ceil() as u64)
        .max(1)
        .min(values.buffer.next_sequence);
    let mut value = None;
    let mut index = 0_u64;
    values.for_each_ordered(enums, |record| {
        index = index
            .checked_add(1)
            .ok_or_else(|| SQLError::Internal("percentile aggregate index overflow".into()))?;
        if index == rank {
            value = Some(record.value);
        }
        Ok(())
    })?;
    Ok(value)
}

pub fn mode_value(values: &AggregateValueBuffer) -> Result<Value, SQLError> {
    mode_value_with_catalog(values.input(), None)
}

fn mode_value_with_catalog(
    values: OrderedRows<'_, AggregateValueRecord>,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Value, SQLError> {
    if values.buffer.next_sequence == 0 {
        return Ok(Value::Null);
    }
    let mut current_value = Value::Null;
    let mut current_count = 0_u64;
    let mut best_value = Value::Null;
    let mut best_count = 0_u64;
    let (types, control) =
        super::ordering::AggregateOrderKeys::parts(values.buffer.key_types.as_deref());
    let key_type = types.first().and_then(|key| key.ty.as_ref());
    values.for_each_ordered(enums, |record| {
        // Group with the same equality as sorting; retain the first group on ties.
        if current_count != 0
            && !uqa_sql::expr::equal_selected_values_with_catalog(
                &current_value,
                &record.value,
                key_type,
                &control,
                enums,
            )?
        {
            if current_count > best_count {
                best_count = current_count;
                best_value = current_value.clone();
            }
            current_count = 0;
        }
        if current_count == 0 {
            current_value = record.value;
        }
        current_count = current_count
            .checked_add(1)
            .ok_or_else(|| SQLError::Internal("mode aggregate count overflow".into()))?;
        Ok(())
    })?;
    if current_count > best_count {
        best_value = current_value;
    }
    Ok(best_value)
}
