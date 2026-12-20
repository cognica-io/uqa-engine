//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Temporal producers use admitted text and borrowed parser tokens.

use super::{
    clock_timestamp_micros, ProductionControl, ProductionString, TemporalDateOrder,
    TemporalInputError, TemporalTimeZone, TemporalValue, ValueRetentionError, MICROS_PER_DAY,
    MICROS_PER_SECOND,
};
use crate::memory::Produced;

impl TemporalValue {
    pub fn parse_same_kind_with_control(
        &self,
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        self.parse_same_kind_at_with_control(input, clock_timestamp_micros(), control)
    }

    /// Parse this temporal family using the caller's Unix-microsecond clock for special input values.
    pub fn parse_same_kind_at_with_control(
        &self,
        input: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        self.parse_same_kind_in_order_with_control(
            input,
            now_micros,
            TemporalDateOrder::default(),
            control,
        )
    }

    /// Parse this family using the caller's date order and transaction clock.
    pub fn parse_same_kind_in_order_with_control(
        &self,
        input: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(match self {
            Self::Date { .. } => {
                Self::date_input_in_order_with_control(input, now_micros, order, control)?
            }
            Self::Time { .. } => {
                Self::time_input_in_order_with_control(input, now_micros, order, control)?
            }
            Self::TimeTz { .. } => {
                Self::time_tz_input_in_order_with_control(input, now_micros, order, control)?
            }
            Self::Timestamp { .. } => {
                Self::timestamp_input_in_order_with_control(input, now_micros, order, control)?
            }
            Self::TimestampTz { .. } => {
                Self::timestamp_tz_input_in_order_with_control(input, now_micros, order, control)?
            }
            Self::Interval { .. } => Self::interval_input_with_control(input, control)?,
        }
        .ok())
    }

    pub fn parse_date_with_control(
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(Self::date_input_with_control(input, clock_timestamp_micros(), control)?.ok())
    }

    pub fn parse_time_with_control(
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(Self::time_input_with_control(input, clock_timestamp_micros(), control)?.ok())
    }

    pub fn parse_time_tz_with_control(
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(Self::time_tz_input_with_control(input, clock_timestamp_micros(), control)?.ok())
    }

    pub fn parse_timestamp_with_control(
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(Self::timestamp_input_with_control(input, clock_timestamp_micros(), control)?.ok())
    }

    pub fn parse_timestamp_tz_with_control(
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(Self::timestamp_tz_input_with_control(input, clock_timestamp_micros(), control)?.ok())
    }

    pub fn parse_interval_with_control(
        input: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Self>, ValueRetentionError> {
        Ok(Self::interval_input_with_control(input, control)?.ok())
    }

    /// `date_in` under production limits, with `now_micros` as the transaction start the special values name; the reading itself allocates nothing, so only cancellation is checked.
    pub fn date_input_with_control(
        text: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        Self::date_input_in_order_with_control(
            text,
            now_micros,
            TemporalDateOrder::default(),
            control,
        )
    }

    /// Read this temporal family with explicit date order under production limits.
    pub fn date_input_in_order_with_control(
        text: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        check_input(text, control)?;
        let value = Self::date_input_in_order(text, now_micros, order);
        control.check()?;
        Ok(value)
    }

    /// `time_in` under production limits.
    pub fn time_input_with_control(
        text: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        Self::time_input_in_order_with_control(
            text,
            now_micros,
            TemporalDateOrder::default(),
            control,
        )
    }

    /// Read this temporal family with explicit date order under production limits.
    pub fn time_input_in_order_with_control(
        text: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        check_input(text, control)?;
        let value = Self::time_input_in_order(text, now_micros, order);
        control.check()?;
        Ok(value)
    }

    /// `timetz_in` under production limits.
    pub fn time_tz_input_with_control(
        text: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        Self::time_tz_input_in_order_with_control(
            text,
            now_micros,
            TemporalDateOrder::default(),
            control,
        )
    }

    /// Read this temporal family with explicit date order under production limits.
    pub fn time_tz_input_in_order_with_control(
        text: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        check_input(text, control)?;
        let value = Self::time_tz_input_in_order(text, now_micros, order);
        control.check()?;
        Ok(value)
    }

    /// `timestamp_in` under production limits.
    pub fn timestamp_input_with_control(
        text: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        Self::timestamp_input_in_order_with_control(
            text,
            now_micros,
            TemporalDateOrder::default(),
            control,
        )
    }

    /// Read this temporal family with explicit date order under production limits.
    pub fn timestamp_input_in_order_with_control(
        text: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        check_input(text, control)?;
        let value = Self::timestamp_input_in_order(text, now_micros, order);
        control.check()?;
        Ok(value)
    }

    /// `timestamptz_in` under production limits.
    pub fn timestamp_tz_input_with_control(
        text: &str,
        now_micros: i64,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        Self::timestamp_tz_input_in_order_with_control(
            text,
            now_micros,
            TemporalDateOrder::default(),
            control,
        )
    }

    /// Read this temporal family with explicit date order under production limits.
    pub fn timestamp_tz_input_in_order_with_control(
        text: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        Self::timestamp_tz_input_in_zone_with_control(
            text,
            now_micros,
            order,
            TemporalTimeZone::UTC,
            control,
        )
    }

    /// Apply the session zone when the timestamp does not already specify an offset.
    pub fn timestamp_tz_input_in_zone_with_control(
        text: &str,
        now_micros: i64,
        order: TemporalDateOrder,
        zone: TemporalTimeZone,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        check_input(text, control)?;
        let value = Self::timestamp_tz_input_in_zone(text, now_micros, order, zone);
        control.check()?;
        Ok(value)
    }

    /// `interval_in` under production limits: the lower-cased copy of the text is admitted against the allowance.
    pub fn interval_input_with_control(
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        control.check()?;
        Self::interval_input_in_style_with_control(
            text,
            super::TemporalIntervalStyle::Postgres,
            control,
        )
    }

    /// Read an interval with the selected SQL sign convention; ISO 8601 input is recognized in every style.
    pub fn interval_input_in_style_with_control(
        text: &str,
        style: super::TemporalIntervalStyle,
        control: &ProductionControl<'_>,
    ) -> Result<Result<Self, TemporalInputError>, ValueRetentionError> {
        control.check()?;
        super::interval_input::parse_interval_literal(text, style, control)
    }

    pub fn to_sql_string_with_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, ValueRetentionError> {
        self.to_sql_string_at_offset_with_control(0, control)
    }

    /// Use the ISO separator and explicit offset minutes of `PostgreSQL` JSON timestamp strings.
    pub fn to_json_string_at_offset_with_control(
        &self,
        seconds_east: i32,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, ValueRetentionError> {
        self.format_at_offset(seconds_east, TimestampOutput::JSON, control)
    }

    /// Render a timestamp with time zone using the UTC offset at that instant.
    /// All other carriers retain their own fields, including the offset of a time with time zone.
    pub fn to_sql_string_at_offset_with_control(
        &self,
        seconds_east: i32,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, ValueRetentionError> {
        self.format_at_offset(seconds_east, TimestampOutput::SQL, control)
    }

    fn format_at_offset(
        &self,
        seconds_east: i32,
        output: TimestampOutput,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<String>, ValueRetentionError> {
        control.check()?;
        if let Some(infinity) = self.infinity() {
            return control.copy_text(infinity.as_str());
        }
        match self {
            Self::Date { days } => super::date_style::format_date(
                *days,
                super::TemporalDateStyle::ISO,
                super::TemporalDateOrder::YearMonthDay,
                control,
            ),
            Self::Time { micros } => format_time(*micros, control),
            Self::TimeTz {
                micros,
                offset_seconds,
            } => {
                let mut out = ProductionString::new(*control);
                out.push_str(&format_time(*micros, control)?)?;
                push_offset(&mut out, *offset_seconds, TimestampOutput::SQL, control)?;
                out.finish()
            }
            Self::Timestamp {
                postgres_micros: micros,
            } => format_timestamp(*micros, None, output, control),
            Self::TimestampTz {
                postgres_micros: micros,
            } => format_timestamp(*micros, Some(seconds_east), output, control),
            Self::Interval {
                months,
                days,
                micros,
            } => super::interval_style::format_interval(
                *months,
                *days,
                *micros,
                super::TemporalIntervalStyle::Postgres,
                control,
            ),
        }
    }
}

pub(super) fn check_input(
    input: &str,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    control.check()?;
    for _ in input.as_bytes().chunks(4096) {
        control.check()?;
    }
    Ok(())
}

pub(super) fn append_fraction(
    out: &mut ProductionString<'_>,
    mut fraction: u64,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    if fraction == 0 {
        return Ok(());
    }
    let mut width = 6;
    while fraction.is_multiple_of(10) {
        fraction /= 10;
        width -= 1;
    }
    out.push('.')?;
    out.push_str(&control.format(format_args!("{fraction:0width$}"))?)
}

fn format_time(
    micros: i64,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, ValueRetentionError> {
    if micros == MICROS_PER_DAY {
        return control.copy_text("24:00:00");
    }
    let mut out = ProductionString::new(*control);
    push_time(&mut out, micros, control)?;
    out.finish()
}

fn push_time(
    out: &mut ProductionString<'_>,
    micros: i64,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let seconds = micros.rem_euclid(MICROS_PER_DAY) / MICROS_PER_SECOND;
    out.push_str(&control.format(format_args!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    ))?)?;
    append_fraction(out, micros.rem_euclid(MICROS_PER_SECOND) as u64, control)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimestampOutput {
    SQL,
    JSON,
}

fn push_offset(
    out: &mut ProductionString<'_>,
    offset_seconds: i32,
    output: TimestampOutput,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let sign = if offset_seconds < 0 { '-' } else { '+' };
    let abs = offset_seconds.unsigned_abs();
    let offset = if output == TimestampOutput::SQL && abs.is_multiple_of(3600) {
        control.format(format_args!("{sign}{:02}", abs / 3600))?
    } else if abs.is_multiple_of(60) {
        control.format(format_args!("{sign}{:02}:{:02}", abs / 3600, abs / 60 % 60))?
    } else {
        control.format(format_args!(
            "{sign}{:02}:{:02}:{:02}",
            abs / 3600,
            abs / 60 % 60,
            abs % 60
        ))?
    };
    out.push_str(&offset)?;
    Ok(())
}

fn format_timestamp(
    micros: i64,
    offset: Option<i32>,
    output: TimestampOutput,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, ValueRetentionError> {
    // Split first so an offset cannot overflow a timestamp near the end of the carrier.
    let local_time = micros.rem_euclid(MICROS_PER_DAY)
        + i64::from(offset.unwrap_or_default()) * MICROS_PER_SECOND;
    let days = (micros.div_euclid(MICROS_PER_DAY) + local_time.div_euclid(MICROS_PER_DAY)) as i32
        + super::POSTGRES_EPOCH_DAYS;
    let (year, month, day) = super::calendar::to_output_calendar(days);
    let mut out = ProductionString::new(*control);
    push_date(&mut out, year, month, day, control)?;
    out.push(match output {
        TimestampOutput::SQL => ' ',
        TimestampOutput::JSON => 'T',
    })?;
    push_time(&mut out, local_time, control)?;
    if let Some(seconds) = offset {
        push_offset(&mut out, seconds, output, control)?;
    }
    push_era(&mut out, year)?;
    out.finish()
}

/// `EncodeDateOnly`'s calendar fields: a year of at least four digits without a sign, counting years before the common era from 1 BC as `-(year - 1)` does, followed by the month and day.
fn push_date(
    out: &mut ProductionString<'_>,
    year: i64,
    month: i64,
    day: i64,
    control: &ProductionControl<'_>,
) -> Result<(), ValueRetentionError> {
    let displayed = if year > 0 { year } else { 1 - year };
    out.push_str(&control.format(format_args!("{displayed:04}-{month:02}-{day:02}"))?)
}

/// The ` BC` suffix `EncodeDateOnly` and `EncodeDateTime` append to a year at or before zero.
fn push_era(out: &mut ProductionString<'_>, year: i64) -> Result<(), ValueRetentionError> {
    if year <= 0 {
        out.push_str(" BC")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
