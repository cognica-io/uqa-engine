//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` date templates share field recognition across parsing and formatting.

use std::fmt::Write;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString},
    TemporalDateTime, ValueRetentionError,
};

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
mod input;
pub(in crate::expr) use input::{parse_date, parse_timestamp};

const TOKENS: &[&str] = &[
    "HH24", "HH12", "IYYY", "IDDD", "YYYY", "MONTH", "IYY", "YYY", "DDD", "MON", "DAY", "IW", "ID",
    "IY", "DY", "YY", "MM", "DD", "HH", "MI", "SS", "US", "MS", "AM", "PM", "BC", "AD", "FX", "I",
    "Y", "D", "J",
];

#[derive(Clone, Copy)]
enum Item<'a> {
    Field {
        name: &'static str,
        spelling: &'a str,
        fill: bool,
    },
    Literal {
        ch: char,
        quoted: bool,
    },
}

struct Template<'a> {
    rest: &'a str,
    quoted: bool,
    parsing: bool,
}

impl<'a> Template<'a> {
    fn new(rest: &'a str) -> Self {
        Self {
            rest,
            quoted: false,
            parsing: false,
        }
    }

    fn field(s: &str, parsing: bool) -> Option<(Item<'_>, &str)> {
        let fill = s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("FM"));
        let translate = parsing && s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("TM"));
        let s = if fill || translate { &s[2..] } else { s };
        let extra = if parsing { input::INPUT_TOKENS } else { &[] };
        extra.iter().chain(TOKENS).find_map(|name| {
            let spelling = s.get(..name.len())?;
            spelling.eq_ignore_ascii_case(name).then_some((
                Item::Field {
                    name,
                    spelling,
                    fill,
                },
                &s[name.len()..],
            ))
        })
    }
    fn next(
        &mut self,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Item<'a>>, ValueRetentionError> {
        loop {
            control.check()?;
            let Some(ch) = self.rest.chars().next() else {
                return Ok(None);
            };
            if ch == '"' {
                self.quoted = !self.quoted;
                self.rest = &self.rest[1..];
                continue;
            }
            if !self.quoted {
                if let Some((field, rest)) = Self::field(self.rest, self.parsing) {
                    self.rest = rest;
                    return Ok(Some(field));
                }
            }
            self.rest = &self.rest[ch.len_utf8()..];
            if ch == '\\' && (self.quoted || self.rest.starts_with('"')) {
                let Some(escaped) = self.rest.chars().next() else {
                    return Ok(None);
                };
                self.rest = &self.rest[escaped.len_utf8()..];
                return Ok(Some(Item::Literal {
                    ch: escaped,
                    quoted: true,
                }));
            }
            return Ok(Some(Item::Literal {
                ch,
                quoted: self.quoted,
            }));
        }
    }
}

fn year_field(date: TemporalDateTime, token: &str) -> (i64, usize) {
    let year = if token.starts_with('I') {
        date.date().iso_week().0
    } else {
        date.year()
    };
    let year = if year > 0 { year } else { 1 - year };
    let width = token.len();
    let digits = if width == 4 {
        year
    } else {
        year % 10_i32.pow(width as u32)
    };
    (i64::from(digits), width)
}

pub(super) fn format(
    value: TemporalDateTime,
    template: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, ValueRetentionError> {
    let mut output = ProductionString::new(*control);
    let mut template = Template::new(template);
    while let Some(item) = template.next(control)? {
        let (token, spelling, fill) = match item {
            Item::Literal { ch, .. } => {
                output.push(ch)?;
                continue;
            }
            Item::Field { name: "FX", .. } => continue,
            Item::Field {
                name,
                spelling,
                fill,
            } => (name, spelling, fill),
        };
        let numeric = match token {
            "YYYY" | "YYY" | "YY" | "Y" | "IYYY" | "IYY" | "IY" | "I" => {
                Some(year_field(value, token))
            }
            "J" => Some((value.date().julian_day(), 1)),
            "IW" => Some((i64::from(value.date().iso_week().1), 2)),
            "ID" => Some((i64::from(value.date().weekday_monday() + 1), 1)),
            "IDDD" => {
                let date = value.date();
                Some((
                    i64::from((date.iso_week().1 - 1) * 7 + date.weekday_monday() + 1),
                    3,
                ))
            }
            "D" => Some((i64::from(value.date().weekday_sunday() + 1), 1)),
            "MM" => Some((i64::from(value.month()), 2)),
            "DD" => Some((i64::from(value.day()), 2)),
            "DDD" => Some((i64::from(value.date().ordinal()), 3)),
            "HH24" => Some((i64::from(value.hour()), 2)),
            "HH12" | "HH" => Some((i64::from((value.hour() + 11) % 12 + 1), 2)),
            "MI" => Some((i64::from(value.minute()), 2)),
            "SS" => Some((i64::from(value.second()), 2)),
            "US" => Some((i64::from(value.subsecond_micros()), 6)),
            "MS" => Some((i64::from(value.subsecond_micros() / 1000), 3)),
            _ => None,
        };
        if let Some((number, width)) = numeric {
            let width = if fill { 0 } else { width };
            if write!(output, "{number:0width$}").is_err() {
                return output.finish();
            }
            continue;
        }
        let text = match token {
            "MONTH" => MONTHS[(value.month() - 1) as usize],
            "MON" => &MONTHS[(value.month() - 1) as usize][..3],
            "DAY" => DAYS[value.date().weekday_sunday() as usize],
            "DY" => &DAYS[value.date().weekday_sunday() as usize][..3],
            "AM" | "PM" => {
                if value.hour() < 12 {
                    "AM"
                } else {
                    "PM"
                }
            }
            "BC" | "AD" => {
                if value.year() <= 0 {
                    "BC"
                } else {
                    "AD"
                }
            }
            _ => unreachable!("template token was selected"),
        };
        for character in text.chars() {
            let character = if spelling.bytes().all(|byte| byte.is_ascii_uppercase()) {
                character.to_ascii_uppercase()
            } else if spelling.bytes().all(|byte| byte.is_ascii_lowercase()) {
                character.to_ascii_lowercase()
            } else {
                character
            };
            output.push(character)?;
        }
        if !fill && matches!(token, "MONTH" | "DAY") {
            for _ in text.len()..9 {
                output.push(' ')?;
            }
        }
    }
    output.finish()
}

#[cfg(test)]
mod tests;
