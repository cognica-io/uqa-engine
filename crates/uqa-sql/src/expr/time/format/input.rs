//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read `PostgreSQL` date templates against the same calendar used by date input and output.

use super::{Item, Template, DAYS, MONTHS};
use crate::error::{Result, SQLError};
use crate::expr::{
    time::{civil_micros, timezone, MICROS_PER_SECOND},
    EngineHook,
};
use uqa_core::{memory::ProductionControl, TemporalDate, TemporalTimeZone, TemporalValue, Value};

pub(super) const INPUT_TOKENS: &[&str] = &[
    "SSSSS", "SSSS", "TZH", "TZM", "TZ", "OF", "A.M.", "P.M.", "A.D.", "B.C.", "FF1", "FF2", "FF3",
    "FF4", "FF5", "FF6", "Y,YYY", "CC", "WW", "W", "RM", "Q",
];

#[derive(Default)]
struct ZoneFields {
    named: Option<TemporalTimeZone>,
    sign: i32,
    hours: i32,
    minutes: i32,
}

#[derive(Default)]
struct Fields {
    convention: Option<Convention>,
    year: i32,
    year_width: usize,
    century: i32,
    week_of_year: i32,
    week_of_month: i32,
    month: i32,
    day: i32,
    ordinal: i32,
    weekday: i32,
    iso_week: i32,
    julian: i32,
    era: i32,
    seconds_of_day: i32,
    hour: i32,
    minute: i32,
    second: i32,
    millisecond: i32,
    microsecond: i32,
    meridiem: i32,
    twelve_hour: bool,
    precision: Option<u32>,
    zone: ZoneFields,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Convention {
    Gregorian,
    ISOWeek,
}

fn diagnostic(
    state: &str,
    message: String,
    detail: Option<String>,
    hint: Option<&str>,
) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: state.into(),
        message,
        detail,
        hint: hint.map(str::to_owned),
    }
}

fn input_error(
    state: &str,
    message: std::fmt::Arguments<'_>,
    detail: Option<&str>,
    control: &ProductionControl<'_>,
) -> SQLError {
    control
        .format(message)
        .and_then(|message| SQLError::produced_diagnostic(state, message, detail, control))
        .unwrap_or_else(SQLError::from)
}

fn set(field: &mut i32, value: i32, spelling: &str) -> Result<()> {
    if *field != 0 && *field != value {
        return Err(diagnostic(
            "22007",
            format!("conflicting values for \"{spelling}\" field in formatting string"),
            Some("This value contradicts a previous setting for the same field type.".into()),
            None,
        ));
    }
    *field = value;
    Ok(())
}

fn skip_spaces(input: &mut &str, control: &ProductionControl<'_>) -> Result<usize> {
    let mut length = 0_usize;
    for _ in input.bytes().take_while(u8::is_ascii_whitespace) {
        if length.is_multiple_of(1024) {
            control.check()?;
        }
        length += 1;
    }
    *input = &input[length..];
    Ok(length)
}

fn byte_prefix(text: &str, width: usize) -> &str {
    let mut end = width.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn number(
    input: &mut &str,
    width: usize,
    fixed: bool,
    spelling: &str,
    control: &ProductionControl<'_>,
) -> Result<(i32, usize)> {
    let leading = skip_spaces(input, control)?;
    let text = *input;
    let prefix = byte_prefix(text, width);
    const WIDTH_HINT: &str =
        "If your source string is not fixed-width, try using the \"FM\" modifier.";
    if fixed && text.len() < width {
        return Err(diagnostic(
            "22007",
            format!("source string too short for \"{spelling}\" formatting field"),
            Some(format!(
                "Field requires {width} characters, but only {} remain.",
                text.len()
            )),
            Some(WIDTH_HINT),
        ));
    }
    let source = if fixed { prefix } else { text };
    let digits = source.strip_prefix(['-', '+']).unwrap_or(source);
    let mut length = 0;
    let sign = if source.starts_with('-') { -1 } else { 1 };
    let mut value = Some(0_i32);
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        if length % 1024 == 0 {
            control.check()?;
        }
        length += 1;
        let digit = sign * i32::from(byte - b'0');
        value = value.and_then(|v| v.checked_mul(10)?.checked_add(digit));
    }
    let used = source.len() - digits.len() + length;
    if length == 0 || (fixed && used != width) {
        let (detail, hint) = if length == 0 {
            ("Value must be an integer.".into(), None)
        } else {
            (
                format!("Field requires {width} characters, but only {used} could be parsed."),
                Some(WIDTH_HINT),
            )
        };
        // PostgreSQL clips this diagnostic to a byte width, even within a UTF-8 character.
        let preview = String::from_utf8_lossy(&text.as_bytes()[..width.min(text.len())]);
        return Err(diagnostic(
            "22007",
            format!("invalid value \"{preview}\" for \"{spelling}\""),
            Some(detail),
            hint,
        ));
    }
    let value = value.ok_or_else(|| {
        diagnostic(
            "22008",
            format!("value for \"{spelling}\" in source string is out of range"),
            Some(format!(
                "Value must be in the range {} to {}.",
                i32::MIN,
                i32::MAX
            )),
            None,
        )
    })?;
    *input = &text[used..];
    Ok((value, leading + used))
}

fn grouped_year(input: &mut &str, control: &ProductionControl<'_>) -> Result<i32> {
    let text = *input;
    let invalid = || {
        input_error(
            "22007",
            format_args!("invalid value \"{text}\" for \"Y,YYY\""),
            None,
            control,
        )
    };
    let component = |input: &mut &str, width: Option<usize>| -> Result<i32> {
        skip_spaces(input, control)?;
        let mut part = *input;
        if let Some(width) = width {
            part = byte_prefix(part, width);
        }
        if !part
            .strip_prefix(['-', '+'])
            .unwrap_or(part)
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit)
        {
            return Err(invalid());
        }
        let (value, used) = number(&mut part, 1, false, "Y,YYY", control)?;
        *input = &input[used..];
        Ok(value)
    };
    let leading = component(input, None)?;
    *input = input.strip_prefix(',').ok_or_else(invalid)?;
    let trailing = component(input, Some(3))?;
    leading
        .checked_mul(1000)
        .and_then(|y| y.checked_add(trailing))
        .ok_or_else(|| {
            diagnostic(
                "22008",
                "value for \"Y,YYY\" in source string is out of range".into(),
                None,
                None,
            )
        })
}

fn word(
    input: &mut &str,
    words: &[&str],
    abbreviated: bool,
    spelling: &str,
    control: &ProductionControl<'_>,
) -> Result<i32> {
    for (index, name) in words.iter().enumerate() {
        let name = if abbreviated { &name[..3] } else { name };
        if input
            .get(..name.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(name))
        {
            *input = &input[name.len()..];
            return Ok(index as i32);
        }
    }
    let mut end = 0;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            break;
        }
        if end % 1024 == 0 {
            control.check()?;
        }
        end += 1;
    }
    let invalid = &input[..end];
    Err(input_error(
        "22007",
        format_args!("invalid value \"{invalid}\" for \"{spelling}\""),
        Some("The given value did not match any of the allowed values for this field."),
        control,
    ))
}

impl ZoneFields {
    fn read(
        &mut self,
        name: &str,
        spelling: &str,
        input: &mut &str,
        fixed: bool,
        negative: bool,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        if name == "TZ" {
            if let Some((used, zone)) = crate::expr::temporal_input::with_abbreviations(|set| {
                set.abbreviation_prefix(input)
            }) {
                self.named = Some(zone);
                self.sign = 0;
                *input = &input[used..];
                return Ok(());
            }
            if input
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            {
                return Err(input_error(
                    "22007",
                    format_args!("invalid value \"{input}\" for \"{spelling}\""),
                    Some("Time zone abbreviation is not recognized."),
                    control,
                ));
            }
        }
        if name != "TZM" {
            self.sign = match input.as_bytes().first() {
                Some(b'-') => {
                    *input = &input[1..];
                    -1
                }
                Some(b'+' | b' ') => {
                    *input = &input[1..];
                    1
                }
                _ if negative => -1,
                _ => 1,
            };
            set(
                &mut self.hours,
                number(input, 2, fixed, spelling, control)?.0,
                spelling,
            )?;
            if name == "TZH" || !input.starts_with(':') {
                return Ok(());
            }
            *input = &input[1..];
        } else if self.sign == 0 {
            self.sign = 1;
        }
        set(
            &mut self.minutes,
            number(input, 2, fixed, spelling, control)?.0,
            spelling,
        )
    }

    fn resolve(
        &self,
        text: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<TemporalTimeZone>> {
        if self.sign == 0 {
            return Ok(self.named);
        }
        let zone = TemporalValue::time_zone_displacement(self.hours.into(), self.minutes.into(), 0)
            .and_then(|seconds| TemporalTimeZone::fixed(seconds * self.sign))
            .ok_or_else(|| {
                input_error(
                    "22009",
                    format_args!("time zone displacement out of range: \"{text}\""),
                    None,
                    control,
                )
            })?;
        Ok(Some(zone))
    }
}

impl Fields {
    fn select_convention(&mut self, name: &str) -> Result<()> {
        let next = match name {
            "IYYY" | "IYY" | "IY" | "I" | "IW" | "ID" | "IDDD" => Convention::ISOWeek,
            "YYYY" | "YYY" | "YY" | "Y" | "MONTH" | "MON" | "MM" | "DDD" | "DD" | "D" | "WW"
            | "W" | "RM" | "Y,YYY" => Convention::Gregorian,
            _ => return Ok(()),
        };
        if self.convention.is_some_and(|prior| prior != next) {
            return Err(diagnostic(
                "22007",
                "invalid combination of date conventions".into(),
                None,
                Some(
                    "Do not mix Gregorian and ISO week date conventions in a formatting template.",
                ),
            ));
        }
        self.convention = Some(next);
        Ok(())
    }

    fn read(
        &mut self,
        name: &str,
        spelling: &str,
        input: &mut &str,
        fixed: bool,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        self.select_convention(name)?;
        match name {
            "MONTH" | "MON" => {
                return set(
                    &mut self.month,
                    word(input, &MONTHS, name == "MON", spelling, control)? + 1,
                    spelling,
                )
            }
            "DAY" | "DY" => {
                return set(
                    &mut self.weekday,
                    word(input, &DAYS, name == "DY", spelling, control)? + 1,
                    spelling,
                )
            }
            "RM" => {
                const ROMAN: [&str; 12] = [
                    "XII", "XI", "X", "IX", "VIII", "VII", "VI", "V", "IV", "III", "II", "I",
                ];
                return set(
                    &mut self.month,
                    12 - word(input, &ROMAN, false, spelling, control)?,
                    spelling,
                );
            }
            "AD" | "BC" | "A.D." | "B.C." => {
                return set(
                    &mut self.era,
                    word(
                        input,
                        if name.len() == 2 {
                            &["AD", "BC"]
                        } else {
                            &["A.D.", "B.C."]
                        },
                        false,
                        spelling,
                        control,
                    )?,
                    spelling,
                )
            }
            "AM" | "PM" | "A.M." | "P.M." => {
                self.twelve_hour = true;
                return set(
                    &mut self.meridiem,
                    word(
                        input,
                        if name.len() == 2 {
                            &["AM", "PM"]
                        } else {
                            &["A.M.", "P.M."]
                        },
                        false,
                        spelling,
                        control,
                    )?,
                    spelling,
                );
            }
            _ => {}
        }
        self.numeric(name, spelling, input, fixed, control)
    }

    fn numeric(
        &mut self,
        name: &str,
        spelling: &str,
        input: &mut &str,
        fixed: bool,
        control: &ProductionControl<'_>,
    ) -> Result<()> {
        if name == "Y,YYY" {
            self.year_width = 4;
            return set(&mut self.year, grouped_year(input, control)?, spelling);
        }
        let width = match name {
            "SSSS" | "SSSSS" => name.len(),
            "W" | "Q" => 1,
            _ if name.starts_with("FF") => {
                let digits = name.as_bytes()[2] - b'0';
                self.precision = Some(u32::from(digits));
                usize::from(digits)
            }
            "YYYY" | "IYYY" => 4,
            "YYY" | "IYY" | "IDDD" | "DDD" | "MS" => 3,
            "I" | "Y" | "D" | "ID" | "J" => 1,
            "US" => 6,
            _ => 2,
        };
        let (mut value, used) = number(input, width, fixed, spelling, control)?;
        let field = match name {
            "YYYY" | "YYY" | "YY" | "Y" | "IYYY" | "IYY" | "IY" | "I" => {
                self.year_width = width;
                if width < 4 && used < 4 {
                    value += match value {
                        ..70 => 2000,
                        70..100 => 1900,
                        100..520 => 2000,
                        520..1000 => 1000,
                        _ => 0,
                    };
                }
                &mut self.year
            }
            "MM" => &mut self.month,
            "CC" => &mut self.century,
            "W" => &mut self.week_of_month,
            "WW" => &mut self.week_of_year,
            "SSSS" | "SSSSS" => &mut self.seconds_of_day,
            "Q" => return Ok(()),
            "DD" => &mut self.day,
            "DDD" | "IDDD" => &mut self.ordinal,
            "IW" => &mut self.iso_week,
            "D" => &mut self.weekday,
            "ID" => {
                set(&mut self.weekday, value, spelling)?;
                self.weekday = if self.weekday >= 7 {
                    1
                } else {
                    self.weekday + 1
                };
                return Ok(());
            }
            "J" => &mut self.julian,
            "HH12" | "HH" | "HH24" => {
                if name != "HH24" {
                    self.twelve_hour = true;
                }
                &mut self.hour
            }
            "MI" => &mut self.minute,
            "SS" => &mut self.second,
            "US" | "MS" | "FF1" | "FF2" | "FF3" | "FF4" | "FF5" | "FF6" => {
                let scale: usize = if name == "MS" { 3 } else { 6 };
                value *= 10_i32.pow(scale.saturating_sub(used) as u32);
                if name == "MS" {
                    &mut self.millisecond
                } else {
                    &mut self.microsecond
                }
            }
            _ => unreachable!("recognized numeric template field"),
        };
        set(field, value, spelling)
    }

    fn time(&self, field_overflow: impl FnOnce() -> SQLError) -> Result<i64> {
        let explicit = |field, derived| if field != 0 { field } else { derived };
        let mut hour = explicit(self.hour, self.seconds_of_day / 3600);
        let minute = explicit(self.minute, self.seconds_of_day / 60 % 60);
        let second = explicit(self.second, self.seconds_of_day % 60);
        if self.twelve_hour && !(1..=12).contains(&hour) {
            return Err(diagnostic(
                "22007",
                format!("hour \"{hour}\" is invalid for the 12-hour clock"),
                None,
                Some("Use the 24-hour clock, or give an hour between 1 and 12."),
            ));
        }
        if self.twelve_hour {
            hour = hour % 12 + 12 * self.meridiem;
        }
        let fraction = i64::from(self.millisecond) * 1000 + i64::from(self.microsecond);
        if !(0..24).contains(&hour)
            || !(0..60).contains(&minute)
            || !(0..60).contains(&second)
            || !(0..1_000_000).contains(&fraction)
        {
            return Err(field_overflow());
        }
        Ok(i64::from((hour * 60 + minute) * 60 + second) * MICROS_PER_SECOND + fraction)
    }

    fn calendar_year(&self) -> Option<i32> {
        let sign = if self.era == 1 { -1 } else { 1 };
        let century = i64::from(self.century) * sign;
        let year = i64::from(self.year);
        let year = if century == 0 || (year != 0 && self.year_width > 2) {
            let signed = year * sign;
            signed + i64::from(signed < 0)
        } else if year == 0 {
            (century - i64::from(century > 0)) * 100 + 1
        } else {
            let suffix = year % 100;
            let prior = century - century.signum() * i64::from(suffix != 0);
            prior * 100 + century.signum() * suffix + i64::from(century < 0)
        };
        i32::try_from(year).ok()
    }

    fn expand_calendar_weeks(&mut self, field_overflow: impl Fn() -> SQLError) -> Result<()> {
        let start_of_week = |week: i32| {
            week.checked_sub(1)
                .and_then(|w| w.checked_mul(7))
                .and_then(|n| n.checked_add(1))
                .ok_or_else(&field_overflow)
        };
        if self.week_of_month != 0 {
            self.day = start_of_week(self.week_of_month)?;
        }
        if self.week_of_year != 0 {
            self.ordinal = start_of_week(self.week_of_year)?;
        }
        Ok(())
    }

    fn finish(
        mut self,
        text: &str,
        target: Target,
        control: &ProductionControl<'_>,
    ) -> Result<Parsed> {
        let field_overflow = || {
            input_error(
                "22008",
                format_args!("date/time field value out of range: \"{text}\""),
                None,
                control,
            )
        };
        let date_overflow = || {
            if matches!(target, Target::Timestamp) {
                return crate::expr::datetime_out_of_range("timestamp");
            }
            input_error(
                "22008",
                format_args!("date out of range: \"{text}\""),
                None,
                control,
            )
        };
        let time = self.time(field_overflow)?;
        let mut year = self.calendar_year().ok_or_else(field_overflow)?;
        self.expand_calendar_weeks(field_overflow)?;
        let mut month = 1;
        let mut day = 1;
        if self.julian != 0 {
            let date = TemporalDate::from_julian_day(self.julian)
                .filter(|d| TemporalValue::date_days_in_range(d.unix_days()))
                .ok_or_else(date_overflow)?;
            (year, month, day) = (date.year(), date.month() as i32, date.day() as i32);
        }
        if self.iso_week != 0 {
            let weekday = match self.weekday {
                0 => 0,
                2.. => self.weekday - 2,
                _ => 6,
            };
            let date = TemporalDate::iso_week_start(year, self.iso_week)
                .and_then(|monday| monday.checked_add_days(weekday))
                .ok_or_else(date_overflow)?;
            (year, month, day) = (date.year(), date.month() as i32, date.day() as i32);
        }
        if self.month != 0 {
            month = self.month;
        }
        if self.day != 0 {
            day = self.day;
        }
        if self.ordinal != 0 && (month <= 1 || day <= 1) {
            if year == 0 && self.era == 0 {
                return Err(diagnostic(
                    "22007",
                    "cannot calculate day of year without year information".into(),
                    None,
                    None,
                ));
            }
            let iso = self.convention == Some(Convention::ISOWeek);
            let first = if iso {
                TemporalDate::iso_week_start(year, 1)
            } else {
                TemporalDate::from_calendar(year, 1, 1)
            }
            .ok_or_else(field_overflow)?;
            let ordinal = self
                .ordinal
                .checked_sub(1)
                .and_then(|d| first.checked_add_days(d))
                .filter(|d| iso || d.year() == year)
                .ok_or_else(field_overflow)?;
            if iso {
                year = ordinal.year();
            }
            if iso || month <= 1 {
                month = ordinal.month() as i32;
            }
            if iso || day <= 1 {
                day = ordinal.day() as i32;
            }
        }
        if !(1..=12).contains(&month)
            || !(1..=TemporalDate::days_in_month(year, month as u32) as i32).contains(&day)
        {
            return Err(field_overflow());
        }
        let date = TemporalDate::from_calendar(year, month as u32, day as u32)
            .filter(|d| {
                matches!(target, Target::Timestamp)
                    || TemporalValue::date_days_in_range(d.unix_days())
            })
            .ok_or_else(date_overflow)?;
        Ok(Parsed {
            days: date.unix_days(),
            time,
            precision: self.precision,
            zone: self.zone.resolve(text, control)?,
        })
    }
}

enum Target {
    Date,
    Timestamp,
}

struct Parsed {
    days: i32,
    time: i64,
    precision: Option<u32>,
    zone: Option<TemporalTimeZone>,
}

pub(in crate::expr) fn parse_date(
    text: &str,
    template: &str,
    control: &ProductionControl<'_>,
) -> Result<TemporalValue> {
    Ok(TemporalValue::Date {
        days: parse(text, template, Target::Date, control)?.days,
    })
}

pub(in crate::expr) fn parse_timestamp(
    text: &str,
    template: &str,
    engine: Option<&dyn EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Value> {
    let parsed = parse(text, template, Target::Timestamp, control)?;
    let local = i64::try_from(civil_micros(parsed.days, parsed.time))
        .map_err(|_| crate::expr::datetime_out_of_range("timestamp"))?;
    let zone = match parsed.zone {
        Some(zone) => zone,
        None => timezone::session_zone(engine, control)?,
    };
    let mut value = Value::Temporal(TemporalValue::TimestampTz {
        postgres_micros: timezone::local_to_utc(zone, local)?,
    });
    if let Some(precision) = parsed.precision {
        crate::expr::casting::round_temporal_precision(&mut value, precision)?;
    }
    Ok(value)
}

// TZH and OF may start with a sign. TZM forces a fixed width on a
// preceding number but does not itself accept an ordinal.
fn numeric_field(name: &str) -> bool {
    !matches!(
        name,
        "DAY"
            | "DY"
            | "MON"
            | "MONTH"
            | "AM"
            | "PM"
            | "AD"
            | "BC"
            | "FX"
            | "A.M."
            | "P.M."
            | "A.D."
            | "B.C."
            | "TZ"
            | "TZH"
            | "OF"
            | "RM"
    )
}

fn parse(
    text: &str,
    template: &str,
    target: Target,
    control: &ProductionControl<'_>,
) -> Result<Parsed> {
    let mut tokens = Template {
        parsing: true,
        ..Template::new(template)
    };
    let mut next_token = tokens.next(control)?;
    let mut input = text;
    let mut fields = Fields::default();
    let mut exact = false;
    let mut first = true;
    let mut skipped: i64 = 0;
    control.check()?;
    while let Some(token) = next_token {
        if input.is_empty() {
            break;
        }
        let ordinal = matches!(token, Item::Field { .. })
            && tokens
                .rest
                .get(..2)
                .is_some_and(|s| s.eq_ignore_ascii_case("TH"));
        if ordinal {
            tokens.rest = &tokens.rest[2..];
        }
        next_token = tokens.next(control)?;
        if !exact
            && (first || matches!(token, Item::Field { .. }))
            && !matches!(token, Item::Field { name: "FX", .. })
        {
            skipped += skip_spaces(&mut input, control)? as i64;
        }
        first = false;
        match token {
            Item::Field { name: "FX", .. } => exact = true,
            Item::Field {
                name,
                spelling,
                fill,
            } => {
                let next_digit = match next_token {
                    Some(Item::Field { name, .. }) => numeric_field(name),
                    Some(Item::Literal { ch, .. }) => ch.is_ascii_digit(),
                    None => false,
                };
                let fixed = !fill && !ordinal && next_digit;
                if matches!(name, "TZ" | "TZH" | "TZM" | "OF") {
                    let negative = skipped > 0 && text[..text.len() - input.len()].ends_with('-');
                    fields
                        .zone
                        .read(name, spelling, &mut input, fixed, negative, control)?;
                } else {
                    fields.read(name, spelling, &mut input, fixed, control)?;
                }
                if ordinal && numeric_field(name) && name != "TZM" {
                    let mut rest = input.chars();
                    rest.nth(1);
                    input = rest.as_str();
                }
                if !exact {
                    skipped = skip_spaces(&mut input, control)? as i64;
                }
            }
            Item::Literal { ch, quoted } => {
                if let Some(next) = input.chars().next() {
                    if !exact && !quoted && (ch.is_ascii_whitespace() || ch.is_ascii_punctuation())
                    {
                        if !next.is_ascii_whitespace() && !next.is_ascii_punctuation() {
                            skipped -= 1;
                            continue;
                        }
                    } else if !exact && skipped > 0 {
                        skipped -= 1;
                        continue;
                    }
                    input = &input[next.len_utf8()..];
                }
            }
        }
    }
    fields.finish(text, target, control)
}
