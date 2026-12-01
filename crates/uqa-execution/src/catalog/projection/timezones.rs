//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The installed time zone views read the same transaction instant and transition data as SQL conversions.

use super::helpers::rows::{bool_value, row, str_value};
use crate::catalog::services::CatalogSession;
use uqa_core::{
    TemporalTimeZone, TemporalValue, TimeZoneAbbreviationSet, TimeZoneAbbreviations, TimeZoneInfo,
    Value,
};
use uqa_sql::{ResultRow, SQLError};

fn instant() -> i64 {
    uqa_sql::expr::transaction_timestamp_or_clock().div_euclid(1_000_000)
}

fn fields(info: TimeZoneInfo<'_>) -> [(&'static str, Value); 3] {
    [
        ("abbrev", str_value(info.abbreviation)),
        (
            "utc_offset",
            Value::Temporal(TemporalValue::Interval {
                months: 0,
                days: 0,
                micros: i64::from(info.utc_offset_seconds) * 1_000_000,
            }),
        ),
        ("is_dst", bool_value(info.is_dst)),
    ]
}

pub(super) fn names() -> Result<Vec<ResultRow>, SQLError> {
    let seconds = instant();
    TemporalTimeZone::names()
        .map(|name| {
            let info =
                TemporalTimeZone::info_at(name, seconds).ok_or_else(timestamp_out_of_range)?;
            let [abbreviation, offset, daylight] = fields(info);
            Ok(row([
                ("name", str_value(name)),
                abbreviation,
                offset,
                daylight,
            ]))
        })
        .collect()
}

pub(super) fn abbreviations(session: &dyn CatalogSession) -> Result<Vec<ResultRow>, SQLError> {
    let (_, zone) = session.show_parameter("TimeZone")?;
    let (_, setting) = session.show_parameter("timezone_abbreviations")?;
    let set = TimeZoneAbbreviationSet::from_setting(&setting).ok_or_else(|| SQLError::Routine {
        sqlstate: "22023".into(),
        message: format!("invalid value for parameter \"timezone_abbreviations\": \"{setting}\""),
    })?;
    let definitions = TimeZoneAbbreviations::new(set, &zone)
        .ok_or_else(|| SQLError::Internal(format!("unknown session time zone {zone}")))?;
    let meanings = definitions
        .catalog_at(instant())
        .ok_or_else(timestamp_out_of_range)?;
    Ok(meanings.into_iter().map(|info| row(fields(info))).collect())
}

fn timestamp_out_of_range() -> SQLError {
    SQLError::Routine {
        sqlstate: "22008".into(),
        message: "timestamp out of range".into(),
    }
}
