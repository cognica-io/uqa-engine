//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Time and timestamp zone conversions share Core's bundled offset selection.

use crate::expr::{datetime_out_of_range, EngineHook, EvalContext, Result, SQLError};
use uqa_core::{
    memory::{Produced, ProductionControl},
    TemporalTimeZone, TemporalValue, Value,
};

pub(in crate::expr) fn eval_timezone(
    args: &[Value],
    context: Option<&EvalContext<'_>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if !matches!(args.len(), 1 | 2) {
        return Err(SQLError::UnknownFunction("timezone".into()));
    }
    let finish = |value| Ok(control.finish(value, control.empty_reservation())?);
    if args.iter().any(|value| matches!(value, Value::Null)) {
        return finish(Value::Null);
    }
    let Some(Value::Temporal(value)) = args.last() else {
        return Err(SQLError::UnknownFunction("timezone".into()));
    };
    if let TemporalValue::TimeTz {
        micros,
        offset_seconds,
    } = value
    {
        let engine = context.and_then(|ctx| ctx.engine);
        let zone = |zone: TemporalTimeZone| {
            let at = engine
                .and_then(EngineHook::transaction_timestamp_micros)
                .unwrap_or_else(crate::expr::current_time::transaction_timestamp_or_clock);
            zone.offset_at_micros(at)
                .ok_or_else(|| datetime_out_of_range("time"))
        };
        let offset = match args {
            [_] => zone(session_zone(engine, control)?)?,
            [Value::Str(name), _] => zone(argument_zone(name)?)?,
            [Value::Temporal(interval @ TemporalValue::Interval { .. }), _] => {
                interval_offset(interval, true, control)?
            }
            _ => return Err(SQLError::UnknownFunction("timezone".into())),
        };
        let delta = (i64::from(offset) - i64::from(*offset_seconds)) * super::MICROS_PER_SECOND;
        return finish(Value::Temporal(TemporalValue::TimeTz {
            micros: (micros + delta).rem_euclid(super::MICROS_PER_DAY),
            offset_seconds: offset,
        }));
    }
    let (micros, to_utc) = match value {
        TemporalValue::Timestamp {
            postgres_micros: micros,
        } => (*micros, true),
        TemporalValue::TimestampTz {
            postgres_micros: micros,
        } => (*micros, false),
        _ => return Err(SQLError::UnknownFunction("timezone".into())),
    };
    // PostgreSQL returns non-finite timestamps before consulting a text zone
    // or validating an interval zone. Strict NULL evaluation still precedes it.
    if let Some(infinity) = value.infinity() {
        return finish(Value::Temporal(if to_utc {
            infinity.timestamp_tz()
        } else {
            infinity.timestamp()
        }));
    }
    let seconds_to_subtract = if args.len() == 1 {
        let zone = session_zone(context.and_then(|context| context.engine), control)?;
        directional_offset(zone, micros, to_utc)?
    } else {
        match &args[0] {
            Value::Str(name) => directional_offset(argument_zone(name)?, micros, to_utc)?,
            Value::Temporal(zone @ TemporalValue::Interval { .. }) => {
                interval_offset(zone, to_utc, control)?
            }
            _ => return Err(SQLError::UnknownFunction("timezone".into())),
        }
    };
    let micros = apply_offset(micros, seconds_to_subtract)?;
    finish(Value::Temporal(if to_utc {
        TemporalValue::TimestampTz {
            postgres_micros: micros,
        }
    } else {
        TemporalValue::Timestamp {
            postgres_micros: micros,
        }
    }))
}

pub(in crate::expr) fn argument_zone(name: &str) -> Result<TemporalTimeZone> {
    let name = zone_name(name);
    crate::expr::temporal_input::with_abbreviations(|definitions| definitions.abbreviation(name))
        .or_else(|| TemporalTimeZone::named(name))
        .ok_or_else(|| unknown_zone(name))
}

/// Resolve a live `TimeZone` setting or inherit the calling statement's captured zone.
pub(in crate::expr) fn session_zone(
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<TemporalTimeZone> {
    read_session_zone(engine, control, |name| named_session_zone(&name))
}

/// A catalog-aware cast admits storage returned by a name-only host callback.
pub(in crate::expr) fn cast_session_zone(
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<TemporalTimeZone> {
    read_session_zone(engine, control, |name| {
        let _memory = control.reserve(name.capacity())?;
        named_session_zone(&name)
    })
}

fn named_session_zone(name: &str) -> Result<TemporalTimeZone> {
    TemporalTimeZone::named(name).ok_or_else(|| unknown_zone(name))
}

fn read_session_zone(
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
    decode_name: impl FnOnce(String) -> Result<TemporalTimeZone>,
) -> Result<TemporalTimeZone> {
    control.check()?;
    let Some(engine) = engine else {
        return Ok(crate::expr::temporal_time_zone());
    };
    let zone = engine.temporal_time_zone()?;
    control.check()?;
    if let Some(zone) = zone {
        return Ok(zone);
    }
    let name = engine.runtime_parameter("TimeZone")?;
    control.check()?;
    name.map_or_else(|| Ok(crate::expr::temporal_time_zone()), decode_name)
}

fn interval_offset(
    zone: &TemporalValue,
    to_utc: bool,
    control: &ProductionControl<'_>,
) -> Result<i32> {
    let TemporalValue::Interval {
        months,
        days,
        micros,
    } = zone
    else {
        unreachable!("caller selects interval arguments")
    };
    let reason = if !zone.is_finite() {
        Some("must be finite")
    } else if *months != 0 || *days != 0 {
        Some("must not include months or days")
    } else {
        None
    };
    if let Some(reason) = reason {
        let text = zone.to_sql_string_with_control(control)?;
        return Err(SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("interval time zone \"{}\" {reason}", text.as_str()),
        });
    }
    // timestamp_izone/timestamptz_izone truncate fractional seconds,
    // apply direction, then narrow the signed offset to C int.
    let seconds = micros / 1_000_000;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "PostgreSQL narrows the signed interval offset to int32"
    )]
    let seconds = (if to_utc { seconds } else { -seconds }) as i32;
    Ok(seconds)
}

pub(super) fn local_to_utc(zone: TemporalTimeZone, micros: i64) -> Result<i64> {
    apply_offset(micros, directional_offset(zone, micros, true)?)
}

fn apply_offset(micros: i64, seconds_to_subtract: i32) -> Result<i64> {
    micros
        .checked_sub(i64::from(seconds_to_subtract) * super::MICROS_PER_SECOND)
        .filter(|micros| TemporalValue::timestamp_micros_in_range(*micros))
        .ok_or_else(|| datetime_out_of_range("timestamp"))
}

fn directional_offset(zone: TemporalTimeZone, micros: i64, to_utc: bool) -> Result<i32> {
    let seconds = micros.div_euclid(1_000_000) + uqa_core::POSTGRES_EPOCH_MICROS / 1_000_000;
    let offset = if to_utc {
        zone.offset_for_local(seconds)
    } else {
        zone.offset_at_postgres_micros(micros)
    }
    .ok_or_else(|| datetime_out_of_range("timestamp"))?;
    Ok(if to_utc { offset } else { -offset })
}

pub(super) fn zone_name(name: &str) -> &str {
    // PostgreSQL's text_to_cstring_buffer clips to TZ_STRLEN_MAX bytes.
    let mut end = name.len().min(255);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

pub(super) fn unknown_zone(name: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: format!("time zone \"{name}\" not recognized"),
    }
}

#[cfg(test)]
mod tests;
