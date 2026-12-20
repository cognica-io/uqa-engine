//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The abbreviation file and the session zone supply both SQL lookup and catalog rows.

use super::super::{abbreviated_local_type, TemporalTimeZone, TimeZoneInfo, Zone};
use super::{local_type_at, Abbreviation, TimeZoneAbbreviationSet, DEFAULT};
use std::sync::Arc;

/// The abbreviation definitions in effect for a session. Named zones borrow the installed data.
#[derive(Clone, Debug)]
pub struct TimeZoneAbbreviations {
    set: TimeZoneAbbreviationSet,
    zone: AbbreviationZone,
}

#[derive(Clone, Debug)]
enum AbbreviationZone {
    Named(&'static tz::TimeZoneRef<'static>),
    Posix(Arc<str>),
}

impl TimeZoneAbbreviations {
    /// The default definitions for a UTC session.
    pub const UTC: Self = Self {
        set: TimeZoneAbbreviationSet::Default,
        zone: AbbreviationZone::Named(&tzdb_data::time_zone::UTC),
    };

    /// Capture the active definitions and the session zone's own designations.
    #[must_use]
    pub fn new(set: TimeZoneAbbreviationSet, session_zone: &str) -> Option<Self> {
        let (zone, _) = TemporalTimeZone::resolve_name(session_zone)?;
        let zone = match zone {
            Zone::Named(zone) => AbbreviationZone::Named(zone),
            _ => AbbreviationZone::Posix(Arc::from(session_zone)),
        };
        Some(Self { set, zone })
    }

    fn session(&self) -> (Zone, Option<(&str, &str)>) {
        match &self.zone {
            AbbreviationZone::Named(zone) => (Zone::Named(zone), None),
            AbbreviationZone::Posix(name) => {
                TemporalTimeZone::resolve_name(name).expect("captured POSIX time zone")
            }
        }
    }

    /// Resolve an abbreviation using the session zone's historical meanings first.
    #[must_use]
    pub fn abbreviation(&self, name: &str) -> Option<TemporalTimeZone> {
        session_abbreviation(self.session(), name).or_else(|| super::resolve(self.set, name))
    }

    /// Match a zone abbreviation at the beginning of a template input. Resolve the
    /// longest spelling using the same session precedence as a complete name.
    #[must_use]
    pub fn abbreviation_prefix(&self, input: &str) -> Option<(usize, TemporalTimeZone)> {
        let session = self.session();
        let mut length = 0;
        let mut consider = |name: &str| {
            if name.len() > length
                && input
                    .get(..name.len())
                    .is_some_and(|s| matches_designation(name, s))
            {
                length = name.len();
            }
        };
        if let (Zone::Named(zone), _) = session {
            for local in zone.local_time_types() {
                consider(local.time_zone_designation());
            }
        } else if let (_, Some((standard, daylight))) = session {
            consider(standard);
            consider(daylight);
        }
        for (name, _) in self.set.overrides().iter().chain(DEFAULT) {
            consider(name);
        }
        if length == 0 {
            return None;
        }
        self.abbreviation(&input[..length])
            .map(|zone| (length, zone))
    }

    /// Resolve the complete zone used by zone-aware truncation.
    #[must_use]
    pub fn named_or_abbreviation(&self, name: &str) -> Option<TemporalTimeZone> {
        self.abbreviation(name)
            .map(TemporalTimeZone::whole_zone)
            .or_else(|| TemporalTimeZone::named(name))
    }

    /// Read the session zone's historical abbreviations and the remaining configured names in view order.
    #[must_use]
    pub fn catalog_at(&self, unix_seconds: i64) -> Option<Vec<TimeZoneInfo<'_>>> {
        let mut rows = session_rows(self.session(), unix_seconds)?;
        let session_count = rows.len();
        let overrides = self.set.overrides();
        for (name, definition) in overrides.iter().chain(
            DEFAULT
                .iter()
                .filter(|(name, _)| super::find(overrides, name).is_none()),
        ) {
            if rows[..session_count]
                .iter()
                .any(|row| row.abbreviation == *name)
            {
                continue;
            }
            let (utc_offset_seconds, is_dst) = match definition {
                Abbreviation::Fixed(offset) => (*offset, false),
                Abbreviation::Daylight(offset) => (*offset, true),
                Abbreviation::Named(zone_name) => {
                    let zone = tzdb_data::find_tz(zone_name.as_bytes())?;
                    let local = abbreviated_local_type(zone, name, unix_seconds, unix_seconds)?;
                    (local.ut_offset(), local.is_dst())
                }
            };
            rows.push(TimeZoneInfo {
                utc_offset_seconds,
                abbreviation: name,
                is_dst,
            });
        }
        rows.sort_by_key(|row| row.abbreviation);
        Some(rows)
    }
}

fn session_abbreviation(
    session: (Zone, Option<(&str, &str)>),
    name: &str,
) -> Option<TemporalTimeZone> {
    match session {
        (Zone::Named(zone), _) => {
            let mut entries = zone
                .local_time_types()
                .iter()
                .filter(|local| matches_designation(local.time_zone_designation(), name));
            let first = entries.next()?;
            if entries.any(|other| {
                other.ut_offset() != first.ut_offset() || other.is_dst() != first.is_dst()
            }) {
                Some(TemporalTimeZone(Zone::Abbreviated {
                    zone,
                    name: first.time_zone_designation(),
                }))
            } else {
                TemporalTimeZone::fixed(first.ut_offset())
            }
        }
        (Zone::Fixed(offset), Some((standard, _))) if matches_designation(standard, name) => {
            TemporalTimeZone::fixed(offset)
        }
        (Zone::Posix(zone), Some((standard, daylight))) => {
            let is_dst = !matches_designation(standard, name);
            (!is_dst || matches_designation(daylight, name))
                .then(|| TemporalTimeZone(Zone::Fixed(zone.designation_offset(is_dst))))
        }
        _ => None,
    }
}

fn matches_designation(designation: &str, name: &str) -> bool {
    designation.bytes().all(|byte| !byte.is_ascii_lowercase())
        && designation.eq_ignore_ascii_case(name)
}

fn session_rows<'a>(
    session: (Zone, Option<(&'a str, &'a str)>),
    unix_seconds: i64,
) -> Option<Vec<TimeZoneInfo<'a>>> {
    let mut rows = Vec::new();
    let mut insert = |abbreviation, utc_offset_seconds, is_dst| {
        if str::bytes(abbreviation).all(|byte| byte.is_ascii_uppercase()) {
            rows.push(TimeZoneInfo {
                utc_offset_seconds,
                abbreviation,
                is_dst,
            });
        }
    };
    match session {
        (Zone::Named(zone), _) => {
            let types = zone.local_time_types();
            for (i, local) in types.iter().enumerate() {
                let name = local.time_zone_designation();
                if types[..i]
                    .iter()
                    .any(|earlier| earlier.time_zone_designation() == name)
                {
                    continue;
                }
                if let Some(meaning) = local_type_at(zone, name, unix_seconds) {
                    insert(name, meaning.ut_offset(), meaning.is_dst());
                }
            }
        }
        (Zone::Fixed(offset), Some((standard, _))) => insert(standard, offset, false),
        (Zone::Posix(zone), Some((standard, daylight))) => {
            insert(standard, zone.designation_offset(false), false);
            // A POSIX specification can store two identical designations. PostgreSQL
            // emits both entries, interpreting each through the first occurrence.
            let is_dst = daylight != standard;
            insert(daylight, zone.designation_offset(is_dst), is_dst);
        }
        _ => return None,
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abbreviation_prefix_preserves_session_precedence_and_consumed_length() {
        let zones = [
            TimeZoneAbbreviations::UTC,
            TimeZoneAbbreviations::new(TimeZoneAbbreviationSet::India, "UTC").unwrap(),
            TimeZoneAbbreviations::new(TimeZoneAbbreviationSet::Default, "Europe/Dublin").unwrap(),
        ];
        for zone in zones {
            for name in ["UTC", "IST", "EST", "CEST"] {
                let input = format!("{}123", name.to_ascii_lowercase());
                let (consumed, selected) = zone.abbreviation_prefix(&input).unwrap();
                assert_eq!(consumed, name.len());
                let expected = zone.abbreviation(name).unwrap();
                assert_eq!(selected.offset_at(0), expected.offset_at(0));
            }
            assert!(zone.abbreviation_prefix("!").is_none());
        }
    }
}
