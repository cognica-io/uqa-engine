//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Allocation-free time zone lookup and local/UTC offset selection.

use tz::{datetime::FoundDateTimeKind, DateTime, TimeZoneRef, UtcDateTime};

mod abbreviations;
pub use abbreviations::{TimeZoneAbbreviationSet, TimeZoneAbbreviations};
mod posix;

#[cfg(test)]
mod tests;

/// An immutable time zone backed by bundled IANA data, a fixed offset, or a POSIX rule.
///
/// Offsets are seconds east of UTC. Names and rule parsing never read host files,
/// environment variables, or the wall clock, and do not allocate.
#[derive(Clone, Copy, Debug)]
pub struct TemporalTimeZone(Zone);

/// A zone's UTC offset, abbreviation and daylight-saving status at an instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeZoneInfo<'a> {
    pub utc_offset_seconds: i32,
    pub abbreviation: &'a str,
    pub is_dst: bool,
}

#[derive(Clone, Copy, Debug)]
enum Zone {
    Named(&'static TimeZoneRef<'static>),
    Abbreviated {
        zone: &'static TimeZoneRef<'static>,
        name: &'static str,
    },
    Fixed(i32),
    Posix(posix::PosixTimeZone),
}

impl TemporalTimeZone {
    /// UTC with a fixed zero offset.
    pub const UTC: Self = Self(Zone::Fixed(0));

    /// Resolve a bundled IANA name or a `PostgreSQL` POSIX time zone specification.
    /// This does not search the SQL timezone-abbreviation table.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::resolve_name(name).map(|(zone, _)| Self(zone))
    }

    fn resolve_name(name: &str) -> Option<(Zone, Option<(&str, &str)>)> {
        if name.len() > 255 || name.as_bytes().contains(&0) {
            return None;
        }
        let key = name.strip_prefix(':').unwrap_or(name);
        // The data crate's generated case-folding also equates punctuation with
        // control bytes. Admit only the alphabet used by IANA names before lookup.
        if key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'_' | b'-' | b'+'))
        {
            // The default POSIX rules file in the PostgreSQL reference installation is the America/New_York zone.
            let zone_name = if key.eq_ignore_ascii_case("posixrules") {
                "America/New_York"
            } else {
                key
            };
            if let Some(zone) = tzdb_data::find_tz(zone_name.as_bytes()) {
                return Some((Zone::Named(zone), None));
            }
        }
        if name.starts_with(':') {
            return None;
        }
        posix::parse(name).map(|(zone, names)| (zone, Some(names)))
    }

    /// Return the offset and abbreviation in use at an instant in a named session zone.
    #[must_use]
    pub fn local_time_type_at(name: &str, unix_seconds: i64) -> Option<(i32, &str)> {
        let info = Self::info_at(name, unix_seconds)?;
        Some((info.utc_offset_seconds, info.abbreviation))
    }

    /// Read all three fields from the same transition used for timestamp conversion.
    #[must_use]
    pub fn info_at(name: &str, unix_seconds: i64) -> Option<TimeZoneInfo<'_>> {
        match Self::resolve_name(name)? {
            (Zone::Named(zone), _) => {
                let local = zone.find_local_time_type(unix_seconds).ok()?;
                Some(TimeZoneInfo {
                    utc_offset_seconds: local.ut_offset(),
                    abbreviation: local.time_zone_designation(),
                    is_dst: local.is_dst(),
                })
            }
            (Zone::Fixed(offset), Some((standard, _))) => Some(TimeZoneInfo {
                utc_offset_seconds: offset,
                abbreviation: standard,
                is_dst: false,
            }),
            (Zone::Posix(zone), Some((standard, daylight))) => {
                let (offset, is_dst) = zone.offset_and_dst_at(unix_seconds)?;
                Some(TimeZoneInfo {
                    utc_offset_seconds: offset,
                    abbreviation: if is_dst { daylight } else { standard },
                    is_dst,
                })
            }
            _ => None,
        }
    }

    /// Resolve a SQL timezone argument, searching `PostgreSQL`'s Default abbreviations first.
    #[must_use]
    pub fn named_or_abbreviation(name: &str) -> Option<Self> {
        Self::abbreviation(name)
            .map(Self::whole_zone)
            .or_else(|| Self::named(name))
    }

    fn whole_zone(self) -> Self {
        match self.0 {
            Zone::Abbreviated { zone, .. } => Self(Zone::Named(zone)),
            _ => self,
        }
    }

    /// Resolve a Default abbreviation, retaining its historical offset meanings.
    ///
    /// Unlike resolving the abbreviation to its whole zone, this selects the
    /// abbreviation's own offset even outside the season when it was in use.
    #[must_use]
    pub fn abbreviation(name: &str) -> Option<Self> {
        abbreviations::resolve(TimeZoneAbbreviationSet::Default, name)
    }

    /// Return the case-correct spelling of a bundled name, preserving alias identity.
    #[must_use]
    pub fn canonical_name(name: &str) -> Option<&'static str> {
        let name = name.strip_prefix(':').unwrap_or(name);
        Self::names().find(|candidate| candidate.eq_ignore_ascii_case(name))
    }

    /// Names accepted from the installed IANA database, including aliases.
    pub fn names() -> impl Iterator<Item = &'static str> {
        tzdb_data::TZ_NAMES
            .iter()
            .copied()
            .chain(std::iter::once("posixrules"))
    }

    /// Construct a fixed offset in seconds east of UTC, within the POSIX parser's range.
    #[must_use]
    pub fn fixed(offset_seconds_east: i32) -> Option<Self> {
        (-604_800..=604_800)
            .contains(&offset_seconds_east)
            .then_some(Self(Zone::Fixed(offset_seconds_east)))
    }

    /// A full zone can be used without a civil date when every recorded offset agrees.
    pub(super) fn constant_offset(self) -> Option<i32> {
        match self.0 {
            Zone::Fixed(offset) => Some(offset),
            Zone::Named(zone) => {
                let types = zone.local_time_types();
                let first = types.first()?.ut_offset();
                types
                    .iter()
                    .all(|entry| entry.ut_offset() == first)
                    .then_some(first)
            }
            Zone::Posix(zone) => {
                let standard = zone.designation_offset(false);
                (standard == zone.designation_offset(true)).then_some(standard)
            }
            Zone::Abbreviated { .. } => None,
        }
    }

    /// Look up the UTC offset at an absolute Unix timestamp, in seconds.
    /// Dynamic abbreviations use their own history and `PostgreSQL`'s civil-time fallback.
    #[must_use]
    pub fn offset_at(self, unix_seconds: i64) -> Option<i32> {
        match self.0 {
            Zone::Fixed(offset) => Some(offset),
            Zone::Named(zone) => zone
                .find_local_time_type(unix_seconds)
                .ok()
                .map(tz::timezone::LocalTimeType::ut_offset),
            Zone::Abbreviated { zone, name } => {
                abbreviated_local_type(zone, name, unix_seconds, unix_seconds)
                    .map(|local| local.ut_offset())
            }
            Zone::Posix(zone) => zone.offset_at(unix_seconds),
        }
    }

    /// Select a UTC offset from Unix microseconds, retaining `PostgreSQL`'s
    /// dynamic-abbreviation probe at second precision relative to the 2000 epoch.
    #[must_use]
    pub fn offset_at_micros(self, unix_micros: i64) -> Option<i32> {
        let seconds = unix_micros.div_euclid(1_000_000);
        self.offset_at_fractional(
            seconds,
            unix_micros < super::POSTGRES_EPOCH_MICROS && unix_micros % 1_000_000 != 0,
        )
    }

    /// Select the offset from the full `PostgreSQL` microsecond carrier without narrowing through Unix microseconds.
    #[must_use]
    pub fn offset_at_postgres_micros(self, postgres_micros: i64) -> Option<i32> {
        let seconds =
            postgres_micros.div_euclid(1_000_000) + super::POSTGRES_EPOCH_MICROS / 1_000_000;
        self.offset_at_fractional(
            seconds,
            postgres_micros < 0 && postgres_micros % 1_000_000 != 0,
        )
    }

    fn offset_at_fractional(self, seconds: i64, fractional_before_epoch: bool) -> Option<i32> {
        if let Zone::Abbreviated { zone, name } = self.0 {
            // timestamptz_to_time_t truncates toward zero at the PostgreSQL
            // epoch; timestamp2tm (including the fallback) floors civil time.
            let probe = seconds + i64::from(fractional_before_epoch);
            abbreviated_local_type(zone, name, probe, seconds).map(|local| local.ut_offset())
        } else {
            self.offset_at(seconds)
        }
    }

    /// Select the offset for civil time represented as Unix seconds without an offset.
    ///
    /// A forward gap uses the offset before the transition; a backward fold uses
    /// the offset after it. This is independent of daylight-saving labels.
    #[must_use]
    pub fn offset_for_local(self, local_unix_seconds: i64) -> Option<i32> {
        match self.0 {
            Zone::Fixed(offset) => Some(offset),
            Zone::Named(zone) => named_local_offset(*zone, local_unix_seconds),
            Zone::Abbreviated { zone, name } => {
                let offset = named_local_offset(*zone, local_unix_seconds)?;
                let utc = local_unix_seconds.checked_sub(i64::from(offset))?;
                Some(
                    abbreviations::local_type_at(zone, name, utc)
                        .map_or(offset, |local| local.ut_offset()),
                )
            }
            Zone::Posix(zone) => zone.offset_for_local(local_unix_seconds),
        }
    }
}

fn abbreviated_local_type(
    zone: &TimeZoneRef<'_>,
    name: &str,
    probe: i64,
    seconds: i64,
) -> Option<tz::timezone::LocalTimeType> {
    if let Some(local) = abbreviations::local_type_at(zone, name, probe) {
        return Some(local);
    }
    // An abbreviation absent from the zone data uses PostgreSQL's civil-time
    // fallback: derive the local time, then resolve its offset again. At a fold
    // this selects the later side, including when the input instant is earlier.
    let offset = zone.find_local_time_type(seconds).ok()?.ut_offset();
    named_local_type(*zone, seconds.checked_add(i64::from(offset))?)
}

fn named_local_offset(zone: TimeZoneRef<'_>, local_seconds: i64) -> Option<i32> {
    named_local_type(zone, local_seconds).map(|local| local.ut_offset())
}

fn named_local_type(
    zone: TimeZoneRef<'_>,
    local_seconds: i64,
) -> Option<tz::timezone::LocalTimeType> {
    let local = UtcDateTime::from_timespec(local_seconds, 0).ok()?;
    let mut candidates = [None; 2];
    let found = DateTime::find_n(
        &mut candidates,
        local.year(),
        local.month(),
        local.month_day(),
        local.hour(),
        local.minute(),
        local.second(),
        0,
        zone,
    )
    .ok()?;
    if !found.is_exhaustive() {
        return None;
    }
    found
        .data()
        .iter()
        .flatten()
        .filter_map(|candidate| {
            let local = match candidate {
                FoundDateTimeKind::Normal(value) => value.local_time_type(),
                FoundDateTimeKind::Skipped {
                    before_transition, ..
                } => before_transition.local_time_type(),
            };
            Some((
                local_seconds.checked_sub(i64::from(local.ut_offset()))?,
                *local,
            ))
        })
        .max_by_key(|(utc, _)| *utc)
        .map(|(_, local)| local)
}
