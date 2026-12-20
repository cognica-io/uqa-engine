//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Date, time, timestamp, and interval conversion: text is read by the type's input function against the statement's transaction clock, a temporal value of another kind converts as the catalog's casts convert it, and any other source has no cast.

use uqa_core::{
    memory::ProductionControl, TemporalDateOrder, TemporalInputError, TemporalIntervalStyle,
    TemporalValue, Value,
};

use crate::ast::{ColumnType, IntervalFields};
use crate::error::{Result, SQLError};
use crate::expr::current_time::{transaction_timestamp_or_clock, TransactionClockScope};
use crate::expr::temporal_input::{
    temporal_date_order, temporal_interval_style, DateOrderScope, IntervalStyleScope,
};

use super::{canonical_cast_source_with_control, undefined_cast};

#[derive(Clone, Copy, Debug)]
pub(super) enum TemporalCastTarget {
    Date,
    Time,
    TimeTz,
    Timestamp,
    TimestampTz,
    Interval,
}

impl TemporalCastTarget {
    /// The type name the input function's diagnostics print (`invalid input syntax for type time`).
    fn input_name(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::Time => "time",
            Self::TimeTz => "time with time zone",
            Self::Timestamp => "timestamp",
            Self::TimestampTz => "timestamp with time zone",
            Self::Interval => "interval",
        }
    }

    /// The type name `format_type` prints in a cast diagnostic (`cannot cast type integer to time without time zone`).
    fn cast_name(self) -> &'static str {
        match self {
            Self::Time => "time without time zone",
            Self::Timestamp => "timestamp without time zone",
            other => other.input_name(),
        }
    }

    /// The input function, reading `text` with `now_micros` as the transaction start the special values name.
    fn read(
        self,
        text: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<std::result::Result<TemporalValue, TemporalInputError>> {
        if matches!(self, Self::Interval) {
            return Ok(TemporalValue::interval_input_in_style_with_control(
                text,
                crate::expr::temporal_interval_style(),
                control,
            )?);
        }
        let fields = crate::expr::temporal_input::with_abbreviations(|abbreviations| {
            uqa_core::CivilTimeInput::read_with_control(
                text,
                crate::expr::temporal_date_order(),
                abbreviations,
                control,
            )
        })?;
        let zone = crate::expr::temporal_time_zone();
        Ok(fields.and_then(|fields| match self {
            Self::Date => fields.date(now_micros, zone),
            Self::Time => fields.time(now_micros, zone),
            Self::TimeTz => fields.time_tz(now_micros, zone),
            Self::Timestamp => fields.timestamp(now_micros, zone),
            Self::TimestampTz => fields.timestamp_tz(now_micros, zone),
            Self::Interval => unreachable!("interval input uses its own grammar"),
        }))
    }
}

/// Test whether a temporal constant still reads as `value` when the date order, interval style, time zone and transaction clock change. An ordinary message must reread session-dependent input.
pub(crate) fn text_input_is_session_independent(
    source: &Value,
    input_type: &ColumnType,
    target: &str,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    let (element, dimensions) =
        crate::catalog::work::inline(input_type.array_shape_with_work(control, &mut ()))?;
    let element = element.without_temporal_modifiers();
    if !matches!(
        element,
        ColumnType::Date
            | ColumnType::Time
            | ColumnType::TimeTz
            | ColumnType::Timestamp
            | ColumnType::TimestampTz
            | ColumnType::Interval
    ) {
        return Ok(false);
    }
    if !matches!(element, ColumnType::Interval) {
        if let Value::Str(text) = source {
            if input_uses_abbreviation(text, dimensions != 0, control)? {
                return Ok(false);
            }
        }
    }
    let reproduces = || match super::cast_value_from_with_control(source, target, None, control) {
        Ok(other) => Ok(*other == *value),
        Err(error) if error.native_resource_error().is_some() => Err(error),
        Err(_) => Ok(false),
    };
    if matches!(element, ColumnType::TimestampTz | ColumnType::TimeTz) {
        // Explicit offsets and absolute instants reproduce in both zones.
        for offset in [0, 3_600] {
            let zone = uqa_core::TemporalTimeZone::fixed(offset).expect("valid UTC offset");
            let _zone = crate::expr::temporal_input::TimeZoneScope::enter(zone);
            if !reproduces()? {
                return Ok(false);
            }
        }
    }
    let current_order = temporal_date_order();
    for order in [
        TemporalDateOrder::MonthDayYear,
        TemporalDateOrder::DayMonthYear,
        TemporalDateOrder::YearMonthDay,
    ] {
        if order != current_order {
            let _order = DateOrderScope::enter(order);
            if !reproduces()? {
                return Ok(false);
            }
        }
    }
    let current_style = temporal_interval_style();
    for style in [
        TemporalIntervalStyle::Postgres,
        TemporalIntervalStyle::PostgresVerbose,
        TemporalIntervalStyle::SQLStandard,
        TemporalIntervalStyle::ISO8601,
    ] {
        if style != current_style {
            let _style = IntervalStyleScope::enter(style);
            if !reproduces()? {
                return Ok(false);
            }
        }
    }
    let _clock = TransactionClockScope::enter(distant_clock(transaction_timestamp_or_clock()));
    reproduces()
}

fn input_uses_abbreviation(
    text: &str,
    array: bool,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    let reads = |token: &str| -> Result<bool> {
        let fields = crate::expr::temporal_input::with_abbreviations(|settings| {
            uqa_core::CivilTimeInput::read_with_control(
                token,
                temporal_date_order(),
                settings,
                control,
            )
        })?;
        Ok(fields.is_ok_and(|input| input.uses_abbreviation()))
    };
    if !array {
        return reads(text);
    }
    let mut used = false;
    super::array::parse_pg_array_literal_with_input(
        text,
        char::from(crate::catalog::type_metadata::DEFAULT_TYPE_DELIMITER),
        control,
        |element| {
            if let Value::Str(token) = &*element {
                used = used || reads(token)?;
            }
            Ok(element)
        },
    )?;
    Ok(used)
}

/// A transaction clock 10,000 days and one hour, one minute and one second away from `micros`, so `now`, `today`, `tomorrow` and `yesterday` resolve to other days and `now` to another time of day.
fn distant_clock(micros: i64) -> i64 {
    const SHIFT: i64 = 10_000 * 86_400_000_000 + 3_661_000_000;
    micros
        .checked_add(SHIFT)
        .unwrap_or_else(|| micros.saturating_sub(SHIFT))
}

/// Cast `v` to the temporal type `target`, with `precision` the type modifier's fractional digits. Text reaches the type through its input function, as `coerce_type` and the I/O conversion casts read it, with the diagnostics of `DateTimeParseError`; a temporal value of another kind converts as the catalog's casts convert it; any other value has no cast to the type.
pub(super) fn cast_temporal(
    v: &Value,
    source_ty: Option<&str>,
    target: TemporalCastTarget,
    precision: Option<&str>,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    let converted = match v {
        Value::Temporal(value) if !value.is_finite() => cast_infinite(value, target)?,
        Value::Temporal(value) => cast_temporal_kind(value, target).map(Value::Temporal),
        Value::Str(text) | Value::FixedChar(text) => Some(Value::Temporal(
            target
                .read(text, crate::expr::transaction_timestamp_or_clock(), control)?
                .map_err(|error| input_error(error, target.input_name(), text))?,
        )),
        _ => None,
    };
    let Some(mut value) = converted else {
        return Err(undefined_cast(
            &canonical_cast_source_with_control(source_ty, v, control)?,
            target.cast_name(),
        ));
    };
    if let Some(precision) = precision {
        round_temporal(&mut value, precision)?;
    }
    Ok(value)
}

/// `AdjustTimestampForTypmod`, `AdjustTimeForTypmod` and `AdjustIntervalForTypmod`: round the fractional seconds to `precision` digits.
fn round_temporal(value: &mut Value, precision: &str) -> Result<()> {
    let precision = precision
        .parse::<u32>()
        .map_err(|_| SQLError::TypeMismatch(format!("invalid temporal precision: {precision}")))?;
    round_temporal_precision(value, precision)
}

pub(in crate::expr) fn round_temporal_precision(value: &mut Value, precision: u32) -> Result<()> {
    let precision = precision.min(TemporalValue::FRACTIONAL_DIGITS);
    let Value::Temporal(value) = value else {
        return Ok(());
    };
    if !value.is_finite() {
        return Ok(());
    }
    let (micros, overflow) = match value {
        TemporalValue::Time { micros } | TemporalValue::TimeTz { micros, .. } => {
            (micros, ("22008", "time"))
        }
        TemporalValue::Interval { micros, .. } => (micros, ("22015", "interval")),
        // PostgreSQL rounds signed timestamps around its 2000 epoch, including ties before that epoch.
        TemporalValue::Timestamp {
            postgres_micros: micros,
        }
        | TemporalValue::TimestampTz {
            postgres_micros: micros,
        } => (micros, ("22008", "timestamp")),
        TemporalValue::Date { .. } => return Ok(()),
    };
    let scale = 10_i128.pow(TemporalValue::FRACTIONAL_DIGITS - precision);
    let offset = i128::from(*micros);
    let rounded = if offset >= 0 {
        (offset + scale / 2) / scale * scale
    } else {
        -((-offset + scale / 2) / scale * scale)
    };
    *micros = i64::try_from(rounded).map_err(|_| SQLError::Routine {
        sqlstate: overflow.0.into(),
        message: format!("{} out of range", overflow.1),
    })?;
    Ok(())
}

/// Cast to `interval` or to `interval` with fields, truncating the fields the declaration excludes as `AdjustIntervalForTypmod` truncates them.
pub(super) fn cast_interval(
    value: &Value,
    source_ty: Option<&str>,
    ty: &str,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    let value = cast_temporal(
        value,
        source_ty,
        TemporalCastTarget::Interval,
        None,
        control,
    )?;
    let column_type = ColumnType::from_sql_name_with_control(ty, control)?;
    let ColumnType::IntervalWithFields { fields, precision } = &*column_type else {
        return Ok(value);
    };
    restrict_interval(value, *fields, *precision)
}

pub(super) fn restrict_interval(
    mut value: Value,
    fields: IntervalFields,
    precision: Option<u32>,
) -> Result<Value> {
    if matches!(&value, Value::Temporal(temporal) if !temporal.is_finite()) {
        return Ok(value);
    }
    let Value::Temporal(TemporalValue::Interval {
        months,
        days,
        micros,
    }) = &mut value
    else {
        return Ok(value);
    };
    match fields {
        IntervalFields::Year => {
            *months = *months / 12 * 12;
            *days = 0;
            *micros = 0;
        }
        IntervalFields::Month | IntervalFields::YearToMonth => {
            *days = 0;
            *micros = 0;
        }
        IntervalFields::Day => *micros = 0,
        IntervalFields::Hour | IntervalFields::DayToHour => {
            *micros = *micros / 3_600_000_000 * 3_600_000_000;
        }
        IntervalFields::Minute | IntervalFields::DayToMinute | IntervalFields::HourToMinute => {
            *micros = *micros / 60_000_000 * 60_000_000;
        }
        IntervalFields::All
        | IntervalFields::Second
        | IntervalFields::DayToSecond
        | IntervalFields::HourToSecond
        | IntervalFields::MinuteToSecond => {}
    }
    if let Some(precision) = precision {
        round_temporal_precision(&mut value, precision)?;
    }
    Ok(value)
}

fn cast_infinite(value: &TemporalValue, target: TemporalCastTarget) -> Result<Option<Value>> {
    use TemporalCastTarget as C;
    use TemporalValue as T;
    let infinity = value.infinity().expect("non-finite temporal cast");
    Ok(Some(match (value, target) {
        (T::Date { .. } | T::Timestamp { .. } | T::TimestampTz { .. }, C::Date) => {
            Value::Temporal(infinity.date())
        }
        (T::Date { .. } | T::Timestamp { .. } | T::TimestampTz { .. }, C::Timestamp) => {
            Value::Temporal(infinity.timestamp())
        }
        (T::Date { .. } | T::Timestamp { .. } | T::TimestampTz { .. }, C::TimestampTz) => {
            Value::Temporal(infinity.timestamp_tz())
        }
        (T::Timestamp { .. } | T::TimestampTz { .. }, C::Time)
        | (T::TimestampTz { .. }, C::TimeTz) => Value::Null,
        (T::Interval { .. }, C::Interval) => Value::Temporal(infinity.interval()),
        (T::Interval { .. }, C::Time) => {
            return Err(SQLError::Routine {
                sqlstate: "22008".into(),
                message: "cannot convert infinite interval to time".into(),
            })
        }
        _ => return Ok(None),
    }))
}

fn cast_temporal_kind(value: &TemporalValue, target: TemporalCastTarget) -> Option<TemporalValue> {
    const MICROS_PER_DAY: i64 = 86_400_000_000;
    match (target, value) {
        (TemporalCastTarget::Date, TemporalValue::Date { days }) => {
            Some(TemporalValue::Date { days: *days })
        }
        (
            TemporalCastTarget::Date,
            TemporalValue::Timestamp {
                postgres_micros: micros,
            }
            | TemporalValue::TimestampTz {
                postgres_micros: micros,
            },
        ) => Some(TemporalValue::Date {
            days: i32::try_from(micros.div_euclid(MICROS_PER_DAY))
                .ok()?
                .checked_add(uqa_core::POSTGRES_EPOCH_DAYS)?,
        }),
        (TemporalCastTarget::Time, TemporalValue::Time { micros })
        | (TemporalCastTarget::Time, TemporalValue::TimeTz { micros, .. }) => {
            Some(TemporalValue::Time { micros: *micros })
        }
        (
            TemporalCastTarget::Time,
            TemporalValue::Timestamp {
                postgres_micros: micros,
            }
            | TemporalValue::TimestampTz {
                postgres_micros: micros,
            },
        )
        | (TemporalCastTarget::Time, TemporalValue::Interval { micros, .. }) => {
            Some(TemporalValue::Time {
                micros: micros.rem_euclid(MICROS_PER_DAY),
            })
        }
        (
            TemporalCastTarget::TimeTz,
            TemporalValue::TimeTz {
                micros,
                offset_seconds,
            },
        ) => Some(TemporalValue::TimeTz {
            micros: *micros,
            offset_seconds: *offset_seconds,
        }),
        (TemporalCastTarget::TimeTz, TemporalValue::Time { micros }) => {
            Some(TemporalValue::TimeTz {
                micros: *micros,
                offset_seconds: 0,
            })
        }
        (
            TemporalCastTarget::TimeTz,
            TemporalValue::TimestampTz {
                postgres_micros: micros,
            },
        ) => Some(TemporalValue::TimeTz {
            micros: micros.rem_euclid(MICROS_PER_DAY),
            offset_seconds: 0,
        }),
        (TemporalCastTarget::Timestamp | TemporalCastTarget::TimestampTz, value) => {
            cast_timestamp_carrier(value, matches!(target, TemporalCastTarget::TimestampTz))
        }
        (
            TemporalCastTarget::Interval,
            TemporalValue::Interval {
                months,
                days,
                micros,
            },
        ) => Some(TemporalValue::Interval {
            months: *months,
            days: *days,
            micros: *micros,
        }),
        (TemporalCastTarget::Interval, TemporalValue::Time { micros }) => {
            Some(TemporalValue::Interval {
                months: 0,
                days: 0,
                micros: *micros,
            })
        }
        _ => None,
    }
}

fn cast_timestamp_carrier(value: &TemporalValue, with_timezone: bool) -> Option<TemporalValue> {
    let postgres_micros = match value {
        TemporalValue::Timestamp { postgres_micros }
        | TemporalValue::TimestampTz { postgres_micros } => *postgres_micros,
        TemporalValue::Date { days } => (i64::from(*days)
            - i64::from(uqa_core::POSTGRES_EPOCH_DAYS))
        .checked_mul(86_400_000_000)?,
        _ => return None,
    };
    Some(if with_timezone {
        TemporalValue::TimestampTz { postgres_micros }
    } else {
        TemporalValue::Timestamp { postgres_micros }
    })
}

/// The diagnostic `DateTimeParseError` reports for input the type `ty` rejects: `22007` for text that is not a value, `22008` for a field or value out of range with the `DateStyle` hint when the month or day order could be the cause, `22009` for a UTC offset out of range, `22023` for an unknown time zone and `22015` for an interval field that does not fit.
fn input_error(error: TemporalInputError, ty: &str, text: &str) -> SQLError {
    let (sqlstate, message, hint) = match error {
        TemporalInputError::InvalidSyntax => (
            "22007",
            format!("invalid input syntax for type {ty}: \"{text}\""),
            None,
        ),
        TemporalInputError::FieldOverflow { date_style } => (
            "22008",
            format!("date/time field value out of range: \"{text}\""),
            date_style.then(|| "Perhaps you need a different \"DateStyle\" setting.".to_string()),
        ),
        TemporalInputError::OutOfRange => {
            let name = if ty == "timestamp with time zone" {
                "timestamp"
            } else {
                ty
            };
            ("22008", format!("{name} out of range: \"{text}\""), None)
        }
        TemporalInputError::ZoneDisplacement => (
            "22009",
            format!("time zone displacement out of range: \"{text}\""),
            None,
        ),
        TemporalInputError::UnknownZone(zone) => (
            "22023",
            format!("time zone \"{zone}\" not recognized"),
            None,
        ),
        TemporalInputError::IntervalOutOfRange => ("22008", "interval out of range".into(), None),
        TemporalInputError::IntervalFieldOverflow => (
            "22015",
            format!("interval field value out of range: \"{text}\""),
            None,
        ),
    };
    SQLError::Diagnostic {
        sqlstate: sqlstate.into(),
        message,
        detail: None,
        hint,
    }
}
