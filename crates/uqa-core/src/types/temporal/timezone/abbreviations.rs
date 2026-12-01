//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{TemporalTimeZone, Zone};

mod catalog;
pub use catalog::TimeZoneAbbreviations;

/// The abbreviation definitions shipped with `PostgreSQL` for the session setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TimeZoneAbbreviationSet {
    #[default]
    Default,
    Australia,
    India,
}

impl TimeZoneAbbreviationSet {
    /// `PostgreSQL` resolves these configuration file names case-sensitively.
    #[must_use]
    pub fn from_setting(name: &str) -> Option<Self> {
        match name {
            "Default" => Some(Self::Default),
            "Australia" => Some(Self::Australia),
            "India" => Some(Self::India),
            _ => None,
        }
    }

    fn overrides(self) -> &'static [(&'static str, Abbreviation)] {
        match self {
            Self::Default => &[],
            Self::Australia => AUSTRALIA,
            Self::India => &[("IST", Abbreviation::Fixed(19800))],
        }
    }

    fn find(self, name: &str) -> Option<&'static (&'static str, Abbreviation)> {
        find(self.overrides(), name).or_else(|| find(DEFAULT, name))
    }
}

enum Abbreviation {
    Fixed(i32),
    Daylight(i32),
    Named(&'static str),
}

pub(super) fn resolve(set: TimeZoneAbbreviationSet, name: &str) -> Option<TemporalTimeZone> {
    let (name, definition) = set.find(name)?;
    match definition {
        Abbreviation::Fixed(offset) | Abbreviation::Daylight(offset) => {
            TemporalTimeZone::fixed(*offset)
        }
        Abbreviation::Named(zone_name) => {
            let zone = tzdb_data::find_tz(zone_name.as_bytes())?;
            Some(TemporalTimeZone(Zone::Abbreviated { zone, name }))
        }
    }
}

fn find(
    entries: &'static [(&'static str, Abbreviation)],
    name: &str,
) -> Option<&'static (&'static str, Abbreviation)> {
    let index = entries
        .binary_search_by(|(candidate, _)| {
            candidate
                .bytes()
                .cmp(name.bytes().map(|byte| byte.to_ascii_uppercase()))
        })
        .ok()?;
    Some(&entries[index])
}

pub(super) fn local_type_at(
    zone: &tz::TimeZoneRef<'_>,
    name: &str,
    unix_seconds: i64,
) -> Option<tz::timezone::LocalTimeType> {
    let transitions = zone.transitions();
    // Bundled IANA zones have no leap corrections. Search the last definition
    // used before the instant, then the pre-transition era, then the first later
    // definition, as PostgreSQL's pg_interpret_timezone_abbrev does.
    let cutoff = transitions.partition_point(|entry| entry.unix_leap_time() <= unix_seconds);
    transitions[..cutoff]
        .iter()
        .rev()
        .map(tz::timezone::Transition::local_time_type_index)
        .chain(std::iter::once(0))
        .chain(
            transitions[cutoff..]
                .iter()
                .map(tz::timezone::Transition::local_time_type_index),
        )
        .map(|index| &zone.local_time_types()[index])
        .find(|local| local.time_zone_designation() == name)
        .copied()
}

// PostgreSQL 18 src/timezone/tznames/Australia includes Default and overrides these entries.
const AUSTRALIA: &[(&str, Abbreviation)] = &[
    ("CST", Abbreviation::Fixed(34200)),
    ("EAST", Abbreviation::Fixed(36000)),
    ("EST", Abbreviation::Fixed(36000)),
    ("SAST", Abbreviation::Fixed(34200)),
    ("SAT", Abbreviation::Fixed(34200)),
    ("WST", Abbreviation::Fixed(28800)),
];

// PostgreSQL 18 src/timezone/tznames/Default. Dynamic abbreviations retain their zone.
const DEFAULT: &[(&str, Abbreviation)] = &[
    ("ACDT", Abbreviation::Daylight(37800)),
    ("ACSST", Abbreviation::Daylight(37800)),
    ("ACST", Abbreviation::Fixed(34200)),
    ("ACT", Abbreviation::Fixed(-18000)),
    ("ACWST", Abbreviation::Fixed(31500)),
    ("ADT", Abbreviation::Daylight(-10800)),
    ("AEDT", Abbreviation::Daylight(39600)),
    ("AESST", Abbreviation::Daylight(39600)),
    ("AEST", Abbreviation::Fixed(36000)),
    ("AFT", Abbreviation::Fixed(16200)),
    ("AKDT", Abbreviation::Daylight(-28800)),
    ("AKST", Abbreviation::Fixed(-32400)),
    ("ALMST", Abbreviation::Daylight(25200)),
    ("ALMT", Abbreviation::Fixed(21600)),
    ("AMST", Abbreviation::Named("Asia/Yerevan")),
    ("AMT", Abbreviation::Fixed(-14400)),
    ("ANAST", Abbreviation::Named("Asia/Anadyr")),
    ("ANAT", Abbreviation::Named("Asia/Anadyr")),
    (
        "ARST",
        Abbreviation::Named("America/Argentina/Buenos_Aires"),
    ),
    ("ART", Abbreviation::Named("America/Argentina/Buenos_Aires")),
    ("AST", Abbreviation::Fixed(-14400)),
    ("AWSST", Abbreviation::Daylight(32400)),
    ("AWST", Abbreviation::Fixed(28800)),
    ("AZOST", Abbreviation::Daylight(0)),
    ("AZOT", Abbreviation::Fixed(-3600)),
    ("AZST", Abbreviation::Named("Asia/Baku")),
    ("AZT", Abbreviation::Named("Asia/Baku")),
    ("BDST", Abbreviation::Daylight(7200)),
    ("BDT", Abbreviation::Fixed(21600)),
    ("BNT", Abbreviation::Fixed(28800)),
    ("BORT", Abbreviation::Fixed(28800)),
    ("BOT", Abbreviation::Fixed(-14400)),
    ("BRA", Abbreviation::Fixed(-10800)),
    ("BRST", Abbreviation::Daylight(-7200)),
    ("BRT", Abbreviation::Fixed(-10800)),
    ("BST", Abbreviation::Daylight(3600)),
    ("BTT", Abbreviation::Fixed(21600)),
    ("CADT", Abbreviation::Daylight(37800)),
    ("CAST", Abbreviation::Fixed(34200)),
    ("CCT", Abbreviation::Fixed(28800)),
    ("CDT", Abbreviation::Daylight(-18000)),
    ("CEST", Abbreviation::Daylight(7200)),
    ("CET", Abbreviation::Fixed(3600)),
    ("CETDST", Abbreviation::Daylight(7200)),
    ("CHADT", Abbreviation::Daylight(49500)),
    ("CHAST", Abbreviation::Fixed(45900)),
    ("CHUT", Abbreviation::Fixed(36000)),
    ("CKT", Abbreviation::Named("Pacific/Rarotonga")),
    ("CLST", Abbreviation::Daylight(-10800)),
    ("CLT", Abbreviation::Named("America/Santiago")),
    ("COT", Abbreviation::Fixed(-18000)),
    ("CST", Abbreviation::Fixed(-21600)),
    ("CXT", Abbreviation::Fixed(25200)),
    ("DAVT", Abbreviation::Named("Antarctica/Davis")),
    ("DDUT", Abbreviation::Fixed(36000)),
    ("EASST", Abbreviation::Named("Pacific/Easter")),
    ("EAST", Abbreviation::Named("Pacific/Easter")),
    ("EAT", Abbreviation::Fixed(10800)),
    ("EDT", Abbreviation::Daylight(-14400)),
    ("EEST", Abbreviation::Daylight(10800)),
    ("EET", Abbreviation::Fixed(7200)),
    ("EETDST", Abbreviation::Daylight(10800)),
    ("EGST", Abbreviation::Daylight(0)),
    ("EGT", Abbreviation::Fixed(-3600)),
    ("EST", Abbreviation::Fixed(-18000)),
    ("FET", Abbreviation::Fixed(10800)),
    ("FJST", Abbreviation::Daylight(46800)),
    ("FJT", Abbreviation::Fixed(43200)),
    ("FKST", Abbreviation::Named("Atlantic/Stanley")),
    ("FKT", Abbreviation::Named("Atlantic/Stanley")),
    ("FNST", Abbreviation::Daylight(-3600)),
    ("FNT", Abbreviation::Fixed(-7200)),
    ("GALT", Abbreviation::Fixed(-21600)),
    ("GAMT", Abbreviation::Fixed(-32400)),
    ("GEST", Abbreviation::Named("Asia/Tbilisi")),
    ("GET", Abbreviation::Named("Asia/Tbilisi")),
    ("GFT", Abbreviation::Fixed(-10800)),
    ("GILT", Abbreviation::Fixed(43200)),
    ("GMT", Abbreviation::Fixed(0)),
    ("GYT", Abbreviation::Named("America/Guyana")),
    ("HKT", Abbreviation::Fixed(28800)),
    ("HST", Abbreviation::Fixed(-36000)),
    ("ICT", Abbreviation::Fixed(25200)),
    ("IDT", Abbreviation::Daylight(10800)),
    ("IOT", Abbreviation::Named("Indian/Chagos")),
    ("IRKST", Abbreviation::Named("Asia/Irkutsk")),
    ("IRKT", Abbreviation::Named("Asia/Irkutsk")),
    ("IRT", Abbreviation::Fixed(12600)),
    ("IST", Abbreviation::Fixed(7200)),
    ("JAYT", Abbreviation::Fixed(32400)),
    ("JST", Abbreviation::Fixed(32400)),
    ("KDT", Abbreviation::Daylight(36000)),
    ("KGST", Abbreviation::Daylight(21600)),
    ("KGT", Abbreviation::Named("Asia/Bishkek")),
    ("KOST", Abbreviation::Named("Pacific/Kosrae")),
    ("KRAST", Abbreviation::Named("Asia/Krasnoyarsk")),
    ("KRAT", Abbreviation::Named("Asia/Krasnoyarsk")),
    ("KST", Abbreviation::Fixed(32400)),
    ("LHDT", Abbreviation::Named("Australia/Lord_Howe")),
    ("LHST", Abbreviation::Fixed(37800)),
    ("LIGT", Abbreviation::Fixed(36000)),
    ("LINT", Abbreviation::Named("Pacific/Kiritimati")),
    ("LKT", Abbreviation::Named("Asia/Colombo")),
    ("MAGST", Abbreviation::Named("Asia/Magadan")),
    ("MAGT", Abbreviation::Named("Asia/Magadan")),
    ("MART", Abbreviation::Fixed(-34200)),
    ("MAWT", Abbreviation::Named("Antarctica/Mawson")),
    ("MDT", Abbreviation::Daylight(-21600)),
    ("MEST", Abbreviation::Daylight(7200)),
    ("MESZ", Abbreviation::Daylight(7200)),
    ("MET", Abbreviation::Fixed(3600)),
    ("METDST", Abbreviation::Daylight(7200)),
    ("MEZ", Abbreviation::Fixed(3600)),
    ("MHT", Abbreviation::Fixed(43200)),
    ("MMT", Abbreviation::Fixed(23400)),
    ("MPT", Abbreviation::Fixed(36000)),
    ("MSD", Abbreviation::Daylight(14400)),
    ("MSK", Abbreviation::Named("Europe/Moscow")),
    ("MST", Abbreviation::Fixed(-25200)),
    ("MUST", Abbreviation::Daylight(18000)),
    ("MUT", Abbreviation::Fixed(14400)),
    ("MVT", Abbreviation::Fixed(18000)),
    ("MYT", Abbreviation::Fixed(28800)),
    ("NDT", Abbreviation::Daylight(-9000)),
    ("NFT", Abbreviation::Fixed(-12600)),
    ("NOVST", Abbreviation::Named("Asia/Novosibirsk")),
    ("NOVT", Abbreviation::Named("Asia/Novosibirsk")),
    ("NPT", Abbreviation::Fixed(20700)),
    ("NST", Abbreviation::Fixed(-12600)),
    ("NUT", Abbreviation::Named("Pacific/Niue")),
    ("NZDT", Abbreviation::Daylight(46800)),
    ("NZST", Abbreviation::Fixed(43200)),
    ("NZT", Abbreviation::Fixed(43200)),
    ("OMSST", Abbreviation::Named("Asia/Omsk")),
    ("OMST", Abbreviation::Named("Asia/Omsk")),
    ("PDT", Abbreviation::Daylight(-25200)),
    ("PET", Abbreviation::Fixed(-18000)),
    ("PETST", Abbreviation::Named("Asia/Kamchatka")),
    ("PETT", Abbreviation::Named("Asia/Kamchatka")),
    ("PGT", Abbreviation::Fixed(36000)),
    ("PHT", Abbreviation::Fixed(28800)),
    ("PKST", Abbreviation::Daylight(21600)),
    ("PKT", Abbreviation::Fixed(18000)),
    ("PMDT", Abbreviation::Daylight(-7200)),
    ("PMST", Abbreviation::Fixed(-10800)),
    ("PONT", Abbreviation::Fixed(39600)),
    ("PST", Abbreviation::Fixed(-28800)),
    ("PWT", Abbreviation::Fixed(32400)),
    ("PYST", Abbreviation::Daylight(-10800)),
    ("PYT", Abbreviation::Named("America/Asuncion")),
    ("RET", Abbreviation::Fixed(14400)),
    ("SADT", Abbreviation::Daylight(37800)),
    ("SAST", Abbreviation::Fixed(7200)),
    ("SCT", Abbreviation::Fixed(14400)),
    ("SGT", Abbreviation::Named("Asia/Singapore")),
    ("TAHT", Abbreviation::Fixed(-36000)),
    ("TFT", Abbreviation::Fixed(18000)),
    ("TJT", Abbreviation::Fixed(18000)),
    ("TKT", Abbreviation::Named("Pacific/Fakaofo")),
    ("TMT", Abbreviation::Named("Asia/Ashgabat")),
    ("TOT", Abbreviation::Fixed(46800)),
    ("TRUT", Abbreviation::Fixed(36000)),
    ("TVT", Abbreviation::Fixed(43200)),
    ("UCT", Abbreviation::Fixed(0)),
    ("ULAST", Abbreviation::Daylight(32400)),
    ("ULAT", Abbreviation::Named("Asia/Ulaanbaatar")),
    ("UT", Abbreviation::Fixed(0)),
    ("UTC", Abbreviation::Fixed(0)),
    ("UYST", Abbreviation::Daylight(-7200)),
    ("UYT", Abbreviation::Fixed(-10800)),
    ("UZST", Abbreviation::Daylight(21600)),
    ("UZT", Abbreviation::Fixed(18000)),
    ("VET", Abbreviation::Named("America/Caracas")),
    ("VLAST", Abbreviation::Named("Asia/Vladivostok")),
    ("VLAT", Abbreviation::Named("Asia/Vladivostok")),
    ("VOLT", Abbreviation::Named("Europe/Volgograd")),
    ("VUT", Abbreviation::Fixed(39600)),
    ("WADT", Abbreviation::Daylight(28800)),
    ("WAKT", Abbreviation::Fixed(43200)),
    ("WAST", Abbreviation::Fixed(25200)),
    ("WAT", Abbreviation::Fixed(3600)),
    ("WDT", Abbreviation::Daylight(32400)),
    ("WET", Abbreviation::Fixed(0)),
    ("WETDST", Abbreviation::Daylight(3600)),
    ("WFT", Abbreviation::Fixed(43200)),
    ("WGST", Abbreviation::Daylight(-7200)),
    ("WGT", Abbreviation::Fixed(-10800)),
    ("XJT", Abbreviation::Fixed(21600)),
    ("YAKST", Abbreviation::Named("Asia/Yakutsk")),
    ("YAKT", Abbreviation::Named("Asia/Yakutsk")),
    ("YAPT", Abbreviation::Fixed(36000)),
    ("YEKST", Abbreviation::Daylight(21600)),
    ("YEKT", Abbreviation::Named("Asia/Yekaterinburg")),
    ("Z", Abbreviation::Fixed(0)),
    ("ZULU", Abbreviation::Fixed(0)),
];
