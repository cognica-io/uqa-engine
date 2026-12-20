//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed timestamp casts use the invoking session's zone before applying the target type modifier.

use uqa_core::{memory::ProductionControl, TemporalValue, Value};

use super::{ColumnType, EngineHook, Result};
use crate::expr::temporal_input::TimeZoneScope;
use crate::expr::time::cast_session_zone;

pub(super) fn cast_scope(
    value: &Value,
    target: Option<&ColumnType>,
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<TimeZoneScope>> {
    if target.is_some_and(super::is_string_type)
        && crate::expr::temporal_output::output_can_contain_instant(value)
    {
        return TimeZoneScope::live(engine, control);
    }
    let mut base = target;
    while let Some(ColumnType::Array(inner) | ColumnType::Domain { base: inner, .. }) = base {
        base = Some(inner);
    }
    if matches!(
        base.map(ColumnType::without_temporal_modifiers),
        Some(
            ColumnType::TimestampTz
                | ColumnType::Range(crate::ast::RangeSubtype::TimestampTz)
                | ColumnType::Multirange(crate::ast::RangeSubtype::TimestampTz)
        )
    ) {
        TimeZoneScope::for_timestamp_input(value, engine, control)
    } else {
        Ok(None)
    }
}

pub(super) fn cast_timestamp(
    value: &Value,
    target: Option<&ColumnType>,
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Option<Value>> {
    let Some(target) = target else {
        return Ok(None);
    };
    let mut base = target;
    while let ColumnType::Domain {
        base: underlying, ..
    } = base
    {
        base = underlying;
    }
    if let Value::Temporal(
        value @ TemporalValue::TimestampTz {
            postgres_micros: micros,
        },
    ) = value
    {
        if matches!(
            base,
            ColumnType::Date | ColumnType::Timestamp | ColumnType::TimestampPrecision(_)
        ) {
            if let Some(infinity) = value.infinity() {
                control.check()?;
                return Ok(Some(Value::Temporal(if matches!(base, ColumnType::Date) {
                    infinity.date()
                } else {
                    infinity.timestamp()
                })));
            }
            let zone = cast_session_zone(engine, control)?;
            let offset = zone
                .offset_at_postgres_micros(*micros)
                .ok_or_else(|| crate::expr::datetime_out_of_range("timestamp"))?;
            let local = i128::from(*micros) + i128::from(offset) * 1_000_000;
            let value = if matches!(base, ColumnType::Date) {
                let days = i32::try_from(
                    local.div_euclid(86_400_000_000) + i128::from(uqa_core::POSTGRES_EPOCH_DAYS),
                )
                .map_err(|_| crate::expr::datetime_out_of_range("date"))?;
                TemporalValue::Date { days }
            } else {
                let micros = i64::try_from(local)
                    .ok()
                    .filter(|micros| TemporalValue::timestamp_micros_in_range(*micros))
                    .ok_or_else(|| crate::expr::datetime_out_of_range("timestamp"))?;
                TemporalValue::Timestamp {
                    postgres_micros: micros,
                }
            };
            return Ok(Some(Value::Temporal(value)));
        }
    }
    if !matches!(
        base,
        ColumnType::TimestampTz | ColumnType::TimestampTzPrecision(_)
    ) {
        return Ok(None);
    }
    let out_of_range = || crate::expr::datetime_out_of_range("timestamp");
    if let Value::Temporal(value @ (TemporalValue::Date { .. } | TemporalValue::Timestamp { .. })) =
        value
    {
        if let Some(infinity) = value.infinity() {
            control.check()?;
            return Ok(Some(Value::Temporal(infinity.timestamp_tz())));
        }
    }
    let local = match value {
        Value::Temporal(TemporalValue::Timestamp {
            postgres_micros: micros,
        }) => *micros,
        Value::Temporal(TemporalValue::Date { days }) => (i64::from(*days)
            - i64::from(uqa_core::POSTGRES_EPOCH_DAYS))
        .checked_mul(86_400_000_000)
        .ok_or_else(out_of_range)?,
        _ => return Ok(None),
    };
    let zone = cast_session_zone(engine, control)?;
    let offset = zone
        .offset_for_local(local.div_euclid(1_000_000) + uqa_core::POSTGRES_EPOCH_MICROS / 1_000_000)
        .ok_or_else(out_of_range)?;
    let micros = local
        .checked_sub(i64::from(offset) * 1_000_000)
        .filter(|micros| TemporalValue::timestamp_micros_in_range(*micros))
        .ok_or_else(out_of_range)?;
    Ok(Some(Value::Temporal(TemporalValue::TimestampTz {
        postgres_micros: micros,
    })))
}
