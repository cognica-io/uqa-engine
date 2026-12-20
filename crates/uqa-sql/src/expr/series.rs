//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The selected series declaration owns input conversion and the type of each step.
//! Both SELECT and FROM consume one admitted value at a time.

use super::{time, EngineHook, IntervalFields, Result, SQLError};
use crate::{catalog::builtin_routines::SeriesFunction, ColumnType};
use std::cmp::Ordering;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    DecimalValue, TemporalTimeZone, TemporalValue, Value,
};

fn invalid(message: impl Into<String>) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: message.into(),
    }
}

fn mismatch() -> SQLError {
    SQLError::Internal("series arguments disagree with the selected signature".into())
}

fn decimal(
    input: Produced<Value>,
    label: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<DecimalValue>> {
    let (Value::Decimal(n), memory) = input.into_parts() else {
        return Err(mismatch());
    };
    if n.is_nan() {
        return Err(invalid(format!("{label} cannot be NaN")));
    }
    if n.is_infinite() {
        return Err(invalid(format!("{label} cannot be infinity")));
    }
    Ok(control.finish(n, memory)?)
}

fn timestamp(value: &Value) -> Result<i64> {
    match value {
        Value::Temporal(
            TemporalValue::Timestamp { postgres_micros }
            | TemporalValue::TimestampTz { postgres_micros },
        ) => Ok(*postgres_micros),
        _ => Err(mismatch()),
    }
}

fn integer(value: &Value) -> Result<i64> {
    match value {
        Value::Int(n) => Ok(*n),
        _ => Err(mismatch()),
    }
}

fn zero_step() -> SQLError {
    invalid("step size cannot equal zero")
}

fn nonzero(order: Ordering) -> Result<Ordering> {
    if order == Ordering::Equal {
        return Err(zero_step());
    }
    Ok(order)
}

enum Series {
    Integer {
        next: Option<i64>,
        end: i64,
        step: i64,
    },
    Numeric {
        next: Option<Produced<DecimalValue>>,
        end: Produced<DecimalValue>,
        step: Produced<DecimalValue>,
    },
    Timestamp {
        next: i64,
        end: i64,
        step: IntervalFields,
        zone: Option<TemporalTimeZone>,
        direction: Ordering,
    },
}

impl Series {
    fn advance(&mut self, control: &ProductionControl<'_>) -> Result<Option<Produced<Value>>> {
        control.check()?;
        let value = match self {
            Self::Integer { next, end, step } => {
                let Some(n) = *next else {
                    return Ok(None);
                };
                if n.cmp(end) == (*step).cmp(&0) {
                    return Ok(None);
                }
                *next = n.checked_add(*step);
                Value::Int(n)
            }
            Self::Numeric { next, end, step } => {
                let Some(current) = next.take() else {
                    return Ok(None);
                };
                let order = current.cmp_with_control(end, control)?;
                if (step.is_negative() && order.is_lt()) || (!step.is_negative() && order.is_gt()) {
                    return Ok(None);
                }
                // A finite step moves monotonically. If its sum no longer fits
                // numeric, that successor is past every representable bound.
                // Keep the current term's scale and propagate resource failures.
                if !order.is_eq() {
                    *next = current.checked_add_with_control(step, control)?;
                }
                let (number, memory) = current.into_parts();
                return Ok(Some(control.finish(Value::Decimal(number), memory)?));
            }
            Self::Timestamp {
                next,
                end,
                step,
                zone,
                direction,
            } => {
                let postgres_micros = *next;
                if postgres_micros.cmp(end) == *direction {
                    return Ok(None);
                }
                *next = time::advance(postgres_micros, *step, *zone)?;
                Value::Temporal(if zone.is_some() {
                    TemporalValue::TimestampTz { postgres_micros }
                } else {
                    TemporalValue::Timestamp { postgres_micros }
                })
            }
        };
        Ok(Some(control.finish(value, control.empty_reservation())?))
    }
}

impl SeriesFunction {
    fn bind(
        self,
        arguments: Vec<Value>,
        engine: &dyn EngineHook,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Series>> {
        use crate::assignment::conversion::convert_value_to_argument_with_control;
        if self.entry.argument_types.len() != arguments.len() {
            return Err(mismatch());
        }
        let mut inputs =
            arguments
                .into_iter()
                .zip(self.entry.argument_types)
                .map(|(value, oid)| {
                    let ty = super::type_by_oid_with_control(
                        u32::try_from(*oid).map_err(|_| mismatch())?,
                        None,
                        control,
                    )?;
                    convert_value_to_argument_with_control(
                        control.retain_external_value(value)?,
                        &ty,
                        engine,
                        control,
                    )
                });
        let first = inputs.next().ok_or_else(mismatch)??;
        let last = inputs.next().ok_or_else(mismatch)??;
        let step = inputs.next().transpose()?;
        let zone = inputs.next().transpose()?;
        if [&first, &last]
            .into_iter()
            .chain(&step)
            .chain(&zone)
            .any(|v| matches!(**v, Value::Null))
        {
            return Ok(None);
        }
        let output = super::type_by_oid_with_control(
            u32::try_from(self.entry.return_type).map_err(|_| mismatch())?,
            None,
            control,
        )?;
        Ok(Some(match *output {
            ColumnType::Integer | ColumnType::BigInteger => {
                let step = step.as_deref().map_or(Ok(1), integer)?;
                nonzero(step.cmp(&0))?;
                Series::Integer {
                    next: Some(integer(&first)?),
                    end: integer(&last)?,
                    step,
                }
            }
            ColumnType::Numeric { .. } => {
                let next = decimal(first, "start value", control)?;
                let end = decimal(last, "stop value", control)?;
                let step = match step {
                    Some(step) => decimal(step, "step size", control)?,
                    None => DecimalValue::from_i64_with_control(1, control)?,
                };
                if step.is_zero() {
                    return Err(zero_step());
                }
                Series::Numeric {
                    next: Some(next),
                    end,
                    step,
                }
            }
            ColumnType::Timestamp | ColumnType::TimestampTz => {
                let Some(Value::Temporal(span)) = step.as_deref() else {
                    return Err(mismatch());
                };
                let zone = match zone.as_deref() {
                    Some(Value::Str(name)) => Some(time::argument_zone(name)?),
                    Some(_) => return Err(mismatch()),
                    None if matches!(*output, ColumnType::TimestampTz) => {
                        Some(time::session_zone(Some(engine), control)?)
                    }
                    None => None,
                };
                let direction = nonzero(span.cmp(&IntervalFields::ZERO.value()))?;
                if !span.is_finite() {
                    return Err(invalid("step size cannot be infinite"));
                }
                Series::Timestamp {
                    next: timestamp(&first)?,
                    end: timestamp(&last)?,
                    step: IntervalFields::of(span).ok_or_else(mismatch)?,
                    zone,
                    direction,
                }
            }
            _ => return Err(mismatch()),
        }))
    }

    /// Transfer each result and its memory reservation to the consuming row.
    pub fn rows(
        self,
        arguments: Vec<Value>,
        engine: &dyn EngineHook,
        control: &ProductionControl<'_>,
    ) -> Result<impl Iterator<Item = Result<Produced<Vec<Value>>>> + Send + 'static> {
        let mut state = self.bind(arguments, engine, control)?;
        let owner = control.capture();
        Ok(std::iter::from_fn(move || {
            let control = owner.control();
            let result = state.as_mut()?.advance(&control).and_then(|value| {
                let Some(value) = value else {
                    return Ok(None);
                };
                let mut row = ProductionVec::new(control);
                row.push_produced(value)?;
                Ok(Some(row.finish()?))
            });
            if !matches!(result, Ok(Some(_))) {
                state = None;
            }
            result.transpose()
        }))
    }
}
